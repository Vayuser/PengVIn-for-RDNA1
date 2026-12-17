//! All Wayland proxies live on a dedicated `wl_event_queue` (via a `wl_display`
//! wrapper), keeping our event thread isolated from Vulkan WSI's own queue.
//! Once the event loop starts, all proxy mutations are marshalled on that single
//! thread via an `eventfd`-woken command queue, while input queries (`focused`,
//! `keys_down`, `pointer`, `take_pointer_delta`, `client_size`) read local state
//! without blocking on the compositor.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use pengvin_probe::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::x11::Pointer;


type WlDisplay = c_void;
type WlEventQueue = c_void;
type WlProxy = c_void;

#[repr(C)]
struct WlMessage {
    name: *const c_char,
    signature: *const c_char,
    types: *const *const WlInterface,
}

#[repr(C)]
struct WlInterface {
    name: *const c_char,
    version: c_int,
    method_count: c_int,
    methods: *const WlMessage,
    event_count: c_int,
    events: *const WlMessage,
}

#[repr(C)]
struct WlArray {
    size: usize,
    alloc: usize,
    data: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
union WlArgument {
    i: i32,
    u: u32,
    f: i32,
    s: *const c_char,
    o: *mut c_void,
    n: u32,
    a: *mut WlArray,
    h: i32,
}

type WlDispatcherFunc = unsafe extern "C" fn(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int;

const WL_MARSHAL_FLAG_DESTROY: u32 = 1 << 0;

const WL_DISPLAY_GET_REGISTRY: u32 = 1;
const WL_REGISTRY_BIND: u32 = 0;
const WL_COMPOSITOR_CREATE_SURFACE: u32 = 0;
const WL_SURFACE_DESTROY: u32 = 0;
const WL_SURFACE_COMMIT: u32 = 6;
const WL_SEAT_GET_POINTER: u32 = 0;
const WL_SEAT_GET_KEYBOARD: u32 = 1;
const WL_SEAT_RELEASE: u32 = 3;
const WL_KEYBOARD_RELEASE: u32 = 0;
const WL_POINTER_SET_CURSOR: u32 = 0;
const WL_POINTER_RELEASE: u32 = 1;
const WL_OUTPUT_RELEASE: u32 = 0;

const WL_SEAT_RELEASE_SINCE_VERSION: u32 = 5;
const WL_KEYBOARD_RELEASE_SINCE_VERSION: u32 = 3;
const WL_POINTER_RELEASE_SINCE_VERSION: u32 = 3;
const WL_OUTPUT_RELEASE_SINCE_VERSION: u32 = 3;

const WL_SEAT_CAPABILITY_POINTER: u32 = 1;
const WL_SEAT_CAPABILITY_KEYBOARD: u32 = 2;
const WL_OUTPUT_MODE_CURRENT: u32 = 1;
const WL_OUTPUT_NAME_SINCE_VERSION: u32 = 4;
const WL_OUTPUT_GEOMETRY: u32 = 0;
const WL_OUTPUT_MODE: u32 = 1;
const WL_OUTPUT_SCALE: u32 = 3;
const WL_OUTPUT_NAME: u32 = 4;
const WL_SURFACE_ENTER: u32 = 0;
const WL_SURFACE_LEAVE: u32 = 1;
const WL_KEYBOARD_KEY_STATE_RELEASED: u32 = 0;
const WL_POINTER_BUTTON_STATE_PRESSED: u32 = 1;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;
const BTN_FORWARD: u32 = 0x115;
const BTN_BACK: u32 = 0x116;
/// `wl_pointer.axis`'s vertical scroll, and how far one wheel notch scrolls where the compositor
/// sends no `axis_discrete` (libinput's 15 degrees per notch).
const WL_POINTER_AXIS_VERTICAL_SCROLL: u32 = 0;
const SCROLL_PER_NOTCH: f64 = 15.0;

const XDG_WM_BASE_DESTROY: u32 = 0;
const XDG_WM_BASE_GET_XDG_SURFACE: u32 = 2;
const XDG_WM_BASE_PONG: u32 = 3;
const XDG_SURFACE_DESTROY: u32 = 0;
const XDG_SURFACE_GET_TOPLEVEL: u32 = 1;
const XDG_SURFACE_ACK_CONFIGURE: u32 = 4;
const XDG_TOPLEVEL_DESTROY: u32 = 0;
const XDG_TOPLEVEL_SET_TITLE: u32 = 2;
const XDG_TOPLEVEL_SET_APP_ID: u32 = 3;
const XDG_TOPLEVEL_SET_FULLSCREEN: u32 = 11;
const XDG_TOPLEVEL_UNSET_FULLSCREEN: u32 = 12;

const ZXDG_DECORATION_MANAGER_V1_DESTROY: u32 = 0;
const ZXDG_DECORATION_MANAGER_V1_GET_TOPLEVEL_DECORATION: u32 = 1;
const ZXDG_TOPLEVEL_DECORATION_V1_DESTROY: u32 = 0;
const ZXDG_TOPLEVEL_DECORATION_V1_SET_MODE: u32 = 1;
const ZXDG_TOPLEVEL_DECORATION_V1_MODE_SERVER_SIDE: u32 = 2;

const ZWP_RELATIVE_POINTER_MANAGER_V1_DESTROY: u32 = 0;
const ZWP_RELATIVE_POINTER_MANAGER_V1_GET_RELATIVE_POINTER: u32 = 1;
const ZWP_RELATIVE_POINTER_V1_DESTROY: u32 = 0;

const ZWP_POINTER_CONSTRAINTS_V1_DESTROY: u32 = 0;
const ZWP_POINTER_CONSTRAINTS_V1_LOCK_POINTER: u32 = 1;
const ZWP_POINTER_CONSTRAINTS_V1_CONFINE_POINTER: u32 = 2;
const ZWP_POINTER_CONSTRAINTS_V1_LIFETIME_PERSISTENT: u32 = 2;
const ZWP_LOCKED_POINTER_V1_DESTROY: u32 = 0;
const ZWP_LOCKED_POINTER_V1_SET_CURSOR_POSITION_HINT: u32 = 1;
const ZWP_CONFINED_POINTER_V1_DESTROY: u32 = 0;

const WP_CURSOR_SHAPE_MANAGER_V1_DESTROY: u32 = 0;
const WP_CURSOR_SHAPE_MANAGER_V1_GET_POINTER: u32 = 1;
const WP_CURSOR_SHAPE_DEVICE_V1_DESTROY: u32 = 0;
const WP_CURSOR_SHAPE_DEVICE_V1_SET_SHAPE: u32 = 1;
const WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_DEFAULT: u32 = 1;

const WP_VIEWPORTER_DESTROY: u32 = 0;
const WP_VIEWPORTER_GET_VIEWPORT: u32 = 1;
const WP_VIEWPORT_DESTROY: u32 = 0;
const WP_VIEWPORT_SET_DESTINATION: u32 = 2;

const WP_FRACTIONAL_SCALE_MANAGER_V1_DESTROY: u32 = 0;
const WP_FRACTIONAL_SCALE_MANAGER_V1_GET_FRACTIONAL_SCALE: u32 = 1;
const WP_FRACTIONAL_SCALE_V1_DESTROY: u32 = 0;
const WP_FRACTIONAL_SCALE_V1_PREFERRED_SCALE: u32 = 0;

const ZWP_IDLE_INHIBIT_MANAGER_V1_DESTROY: u32 = 0;
const ZWP_IDLE_INHIBIT_MANAGER_V1_CREATE_INHIBITOR: u32 = 1;
const ZWP_IDLE_INHIBITOR_V1_DESTROY: u32 = 0;

const WP_CONTENT_TYPE_MANAGER_V1_DESTROY: u32 = 0;
const WP_CONTENT_TYPE_MANAGER_V1_GET_SURFACE_CONTENT_TYPE: u32 = 1;
const WP_CONTENT_TYPE_V1_DESTROY: u32 = 0;
const WP_CONTENT_TYPE_V1_SET_CONTENT_TYPE: u32 = 1;
const WP_CONTENT_TYPE_V1_TYPE_GAME: u32 = 3;

struct Protocols {
    xdg_wm_base: *const WlInterface,
    xdg_surface: *const WlInterface,
    xdg_toplevel: *const WlInterface,
    decoration_manager: *const WlInterface,
    toplevel_decoration: *const WlInterface,
    relative_pointer_manager: *const WlInterface,
    relative_pointer: *const WlInterface,
    pointer_constraints: *const WlInterface,
    locked_pointer: *const WlInterface,
    confined_pointer: *const WlInterface,
    cursor_shape_manager: *const WlInterface,
    cursor_shape_device: *const WlInterface,
    idle_inhibit_manager: *const WlInterface,
    idle_inhibitor: *const WlInterface,
    viewporter: *const WlInterface,
    viewport: *const WlInterface,
    fractional_scale_manager: *const WlInterface,
    fractional_scale: *const WlInterface,
    content_type_manager: *const WlInterface,
    content_type: *const WlInterface,
}

struct Wayland {
    display_connect: unsafe extern "C" fn(*const c_char) -> *mut WlDisplay,
    display_disconnect: unsafe extern "C" fn(*mut WlDisplay),
    display_get_fd: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    display_flush: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    display_roundtrip_queue: unsafe extern "C" fn(*mut WlDisplay, *mut WlEventQueue) -> c_int,
    display_dispatch_queue_pending:
        unsafe extern "C" fn(*mut WlDisplay, *mut WlEventQueue) -> c_int,
    display_prepare_read_queue: unsafe extern "C" fn(*mut WlDisplay, *mut WlEventQueue) -> c_int,
    display_read_events: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    display_cancel_read: unsafe extern "C" fn(*mut WlDisplay),
    display_get_error: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    display_create_queue: unsafe extern "C" fn(*mut WlDisplay) -> *mut WlEventQueue,
    event_queue_destroy: unsafe extern "C" fn(*mut WlEventQueue),
    proxy_create_wrapper: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    proxy_wrapper_destroy: unsafe extern "C" fn(*mut c_void),
    proxy_set_queue: unsafe extern "C" fn(*mut WlProxy, *mut WlEventQueue),
    proxy_get_version: unsafe extern "C" fn(*mut WlProxy) -> u32,
    proxy_destroy: unsafe extern "C" fn(*mut WlProxy),
    proxy_add_dispatcher:
        unsafe extern "C" fn(*mut WlProxy, WlDispatcherFunc, *const c_void, *mut c_void) -> c_int,
    proxy_marshal_array_flags: unsafe extern "C" fn(
        *mut WlProxy,
        u32,
        *const WlInterface,
        u32,
        u32,
        *mut WlArgument,
    ) -> *mut WlProxy,

    wl_registry_interface: *const WlInterface,
    wl_compositor_interface: *const WlInterface,
    wl_surface_interface: *const WlInterface,
    wl_seat_interface: *const WlInterface,
    wl_keyboard_interface: *const WlInterface,
    wl_pointer_interface: *const WlInterface,
    wl_output_interface: *const WlInterface,

    protocols: Protocols,
}

// SAFETY: `Wayland` holds only immutable function pointers and `'static`
// protocol descriptors created once during `load()`.
unsafe impl Send for Wayland {}
// SAFETY: as above.
unsafe impl Sync for Wayland {}

const NOT_FOUND: &str = "libwayland-client.so.0 not found";

fn wayland() -> Result<&'static Wayland, String> {
    static WL: OnceLock<Result<Wayland, String>> = OnceLock::new();
    WL.get_or_init(load).as_ref().map_err(Clone::clone)
}

fn leak_types(types: Vec<*const WlInterface>) -> *const *const WlInterface {
    Box::leak(types.into_boxed_slice()).as_ptr()
}

fn leak_messages(msgs: Vec<WlMessage>) -> *const WlMessage {
    Box::leak(msgs.into_boxed_slice()).as_ptr()
}

fn alloc_interface() -> *mut WlInterface {
    Box::into_raw(Box::new(WlInterface {
        name: ptr::null(),
        version: 0,
        method_count: 0,
        methods: ptr::null(),
        event_count: 0,
        events: ptr::null(),
    }))
}

fn build_protocols(
    wl_surface: *const WlInterface,
    wl_seat: *const WlInterface,
    wl_pointer: *const WlInterface,
    wl_output: *const WlInterface,
    wl_region: *const WlInterface,
) -> Protocols {
    let nulls = leak_types(vec![ptr::null(); 8]);

    let xdg_wm_base = alloc_interface();
    let xdg_positioner = alloc_interface();
    let xdg_surface = alloc_interface();
    let xdg_toplevel = alloc_interface();
    let xdg_popup = alloc_interface();
    let decoration_manager = alloc_interface();
    let toplevel_decoration = alloc_interface();
    let relative_pointer_manager = alloc_interface();
    let relative_pointer = alloc_interface();
    let pointer_constraints = alloc_interface();
    let locked_pointer = alloc_interface();
    let confined_pointer = alloc_interface();
    let cursor_shape_manager = alloc_interface();
    let cursor_shape_device = alloc_interface();
    let idle_inhibit_manager = alloc_interface();
    let idle_inhibitor = alloc_interface();
    let viewporter = alloc_interface();
    let viewport = alloc_interface();
    let fractional_scale_manager = alloc_interface();
    let fractional_scale = alloc_interface();
    let content_type_manager = alloc_interface();
    let content_type = alloc_interface();

    let msg = |name: &'static CStr, signature: &'static CStr, types: *const *const WlInterface| {
        WlMessage {
            name: name.as_ptr(),
            signature: signature.as_ptr(),
            types,
        }
    };

    // SAFETY: each `alloc_interface()` pointer is uniquely owned here until
    // published immutably in `Protocols`.
    unsafe {
        *xdg_positioner = WlInterface {
            name: c"xdg_positioner".as_ptr(),
            version: 1,
            method_count: 7,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(c"set_size", c"ii", nulls),
                msg(c"set_anchor_rect", c"iiii", nulls),
                msg(c"set_anchor", c"u", nulls),
                msg(c"set_gravity", c"u", nulls),
                msg(c"set_constraint_adjustment", c"u", nulls),
                msg(c"set_offset", c"ii", nulls),
            ]),
            event_count: 0,
            events: ptr::null(),
        };

        *xdg_popup = WlInterface {
            name: c"xdg_popup".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(c"grab", c"ou", leak_types(vec![wl_seat, ptr::null()])),
            ]),
            event_count: 2,
            events: leak_messages(vec![
                msg(c"configure", c"iiii", nulls),
                msg(c"popup_done", c"", nulls),
            ]),
        };

        *xdg_wm_base = WlInterface {
            name: c"xdg_wm_base".as_ptr(),
            version: 1,
            method_count: 4,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(
                    c"create_positioner",
                    c"n",
                    leak_types(vec![xdg_positioner.cast_const()]),
                ),
                msg(
                    c"get_xdg_surface",
                    c"no",
                    leak_types(vec![xdg_surface.cast_const(), wl_surface]),
                ),
                msg(c"pong", c"u", nulls),
            ]),
            event_count: 1,
            events: leak_messages(vec![msg(c"ping", c"u", nulls)]),
        };

        *xdg_surface = WlInterface {
            name: c"xdg_surface".as_ptr(),
            version: 1,
            method_count: 5,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(
                    c"get_toplevel",
                    c"n",
                    leak_types(vec![xdg_toplevel.cast_const()]),
                ),
                msg(
                    c"get_popup",
                    c"n?oo",
                    leak_types(vec![
                        xdg_popup.cast_const(),
                        xdg_surface.cast_const(),
                        xdg_positioner.cast_const(),
                    ]),
                ),
                msg(c"set_window_geometry", c"iiii", nulls),
                msg(c"ack_configure", c"u", nulls),
            ]),
            event_count: 1,
            events: leak_messages(vec![msg(c"configure", c"u", nulls)]),
        };

        *xdg_toplevel = WlInterface {
            name: c"xdg_toplevel".as_ptr(),
            version: 1,
            method_count: 14,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(
                    c"set_parent",
                    c"?o",
                    leak_types(vec![xdg_toplevel.cast_const()]),
                ),
                msg(c"set_title", c"s", nulls),
                msg(c"set_app_id", c"s", nulls),
                msg(
                    c"show_window_menu",
                    c"ouii",
                    leak_types(vec![wl_seat, ptr::null(), ptr::null(), ptr::null()]),
                ),
                msg(c"move", c"ou", leak_types(vec![wl_seat, ptr::null()])),
                msg(
                    c"resize",
                    c"ouu",
                    leak_types(vec![wl_seat, ptr::null(), ptr::null()]),
                ),
                msg(c"set_max_size", c"ii", nulls),
                msg(c"set_min_size", c"ii", nulls),
                msg(c"set_maximized", c"", nulls),
                msg(c"unset_maximized", c"", nulls),
                msg(c"set_fullscreen", c"?o", leak_types(vec![wl_output])),
                msg(c"unset_fullscreen", c"", nulls),
                msg(c"set_minimized", c"", nulls),
            ]),
            event_count: 2,
            events: leak_messages(vec![
                msg(c"configure", c"iia", nulls),
                msg(c"close", c"", nulls),
            ]),
        };

        *decoration_manager = WlInterface {
            name: c"zxdg_decoration_manager_v1".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(
                    c"get_toplevel_decoration",
                    c"no",
                    leak_types(vec![
                        toplevel_decoration.cast_const(),
                        xdg_toplevel.cast_const(),
                    ]),
                ),
            ]),
            event_count: 0,
            events: ptr::null(),
        };
        *toplevel_decoration = WlInterface {
            name: c"zxdg_toplevel_decoration_v1".as_ptr(),
            version: 1,
            method_count: 3,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(c"set_mode", c"u", nulls),
                msg(c"unset_mode", c"", nulls),
            ]),
            event_count: 1,
            events: leak_messages(vec![msg(c"configure", c"u", nulls)]),
        };

        *relative_pointer_manager = WlInterface {
            name: c"zwp_relative_pointer_manager_v1".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(
                    c"get_relative_pointer",
                    c"no",
                    leak_types(vec![relative_pointer.cast_const(), wl_pointer]),
                ),
            ]),
            event_count: 0,
            events: ptr::null(),
        };
        *relative_pointer = WlInterface {
            name: c"zwp_relative_pointer_v1".as_ptr(),
            version: 1,
            method_count: 1,
            methods: leak_messages(vec![msg(c"destroy", c"", nulls)]),
            event_count: 1,
            events: leak_messages(vec![msg(c"relative_motion", c"uuffff", nulls)]),
        };

        *confined_pointer = WlInterface {
            name: c"zwp_confined_pointer_v1".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(c"set_region", c"?o", leak_types(vec![wl_region])),
            ]),
            event_count: 2,
            events: leak_messages(vec![
                msg(c"confined", c"", nulls),
                msg(c"unconfined", c"", nulls),
            ]),
        };
        *pointer_constraints = WlInterface {
            name: c"zwp_pointer_constraints_v1".as_ptr(),
            version: 1,
            method_count: 3,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(
                    c"lock_pointer",
                    c"noo?ou",
                    leak_types(vec![
                        locked_pointer.cast_const(),
                        wl_surface,
                        wl_pointer,
                        wl_region,
                        ptr::null(),
                    ]),
                ),
                msg(
                    c"confine_pointer",
                    c"noo?ou",
                    leak_types(vec![
                        confined_pointer.cast_const(),
                        wl_surface,
                        wl_pointer,
                        wl_region,
                        ptr::null(),
                    ]),
                ),
            ]),
            event_count: 0,
            events: ptr::null(),
        };
        *locked_pointer = WlInterface {
            name: c"zwp_locked_pointer_v1".as_ptr(),
            version: 1,
            method_count: 3,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(c"set_cursor_position_hint", c"ff", nulls),
                msg(c"set_region", c"?o", leak_types(vec![wl_region])),
            ]),
            event_count: 2,
            events: leak_messages(vec![
                msg(c"locked", c"", nulls),
                msg(c"unlocked", c"", nulls),
            ]),
        };

        *cursor_shape_manager = WlInterface {
            name: c"wp_cursor_shape_manager_v1".as_ptr(),
            version: 1,
            method_count: 3,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(
                    c"get_pointer",
                    c"no",
                    leak_types(vec![cursor_shape_device.cast_const(), wl_pointer]),
                ),
                msg(
                    c"get_tablet_tool_v2",
                    c"no",
                    leak_types(vec![cursor_shape_device.cast_const(), ptr::null()]),
                ),
            ]),
            event_count: 0,
            events: ptr::null(),
        };
        *cursor_shape_device = WlInterface {
            name: c"wp_cursor_shape_device_v1".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(c"set_shape", c"uu", nulls),
            ]),
            event_count: 0,
            events: ptr::null(),
        };

        *idle_inhibit_manager = WlInterface {
            name: c"zwp_idle_inhibit_manager_v1".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(
                    c"create_inhibitor",
                    c"no",
                    leak_types(vec![idle_inhibitor.cast_const(), wl_surface]),
                ),
            ]),
            event_count: 0,
            events: ptr::null(),
        };
        *idle_inhibitor = WlInterface {
            name: c"zwp_idle_inhibitor_v1".as_ptr(),
            version: 1,
            method_count: 1,
            methods: leak_messages(vec![msg(c"destroy", c"", nulls)]),
            event_count: 0,
            events: ptr::null(),
        };

        *viewporter = WlInterface {
            name: c"wp_viewporter".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(
                    c"get_viewport",
                    c"no",
                    leak_types(vec![viewport.cast_const(), wl_surface]),
                ),
            ]),
            event_count: 0,
            events: ptr::null(),
        };
        *viewport = WlInterface {
            name: c"wp_viewport".as_ptr(),
            version: 1,
            method_count: 3,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(c"set_source", c"ffff", nulls),
                msg(c"set_destination", c"ii", nulls),
            ]),
            event_count: 0,
            events: ptr::null(),
        };

        *fractional_scale_manager = WlInterface {
            name: c"wp_fractional_scale_manager_v1".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(
                    c"get_fractional_scale",
                    c"no",
                    leak_types(vec![fractional_scale.cast_const(), wl_surface]),
                ),
            ]),
            event_count: 0,
            events: ptr::null(),
        };
        *fractional_scale = WlInterface {
            name: c"wp_fractional_scale_v1".as_ptr(),
            version: 1,
            method_count: 1,
            methods: leak_messages(vec![msg(c"destroy", c"", nulls)]),
            event_count: 1,
            events: leak_messages(vec![msg(c"preferred_scale", c"u", nulls)]),
        };

        *content_type_manager = WlInterface {
            name: c"wp_content_type_manager_v1".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(
                    c"get_surface_content_type",
                    c"no",
                    leak_types(vec![content_type.cast_const(), wl_surface]),
                ),
            ]),
            event_count: 0,
            events: ptr::null(),
        };
        *content_type = WlInterface {
            name: c"wp_content_type_v1".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(c"set_content_type", c"u", nulls),
            ]),
            event_count: 0,
            events: ptr::null(),
        };
    }

    Protocols {
        xdg_wm_base: xdg_wm_base.cast_const(),
        xdg_surface: xdg_surface.cast_const(),
        xdg_toplevel: xdg_toplevel.cast_const(),
        decoration_manager: decoration_manager.cast_const(),
        toplevel_decoration: toplevel_decoration.cast_const(),
        relative_pointer_manager: relative_pointer_manager.cast_const(),
        relative_pointer: relative_pointer.cast_const(),
        pointer_constraints: pointer_constraints.cast_const(),
        locked_pointer: locked_pointer.cast_const(),
        confined_pointer: confined_pointer.cast_const(),
        cursor_shape_manager: cursor_shape_manager.cast_const(),
        cursor_shape_device: cursor_shape_device.cast_const(),
        idle_inhibit_manager: idle_inhibit_manager.cast_const(),
        idle_inhibitor: idle_inhibitor.cast_const(),
        viewporter: viewporter.cast_const(),
        viewport: viewport.cast_const(),
        fractional_scale_manager: fractional_scale_manager.cast_const(),
        fractional_scale: fractional_scale.cast_const(),
        content_type_manager: content_type_manager.cast_const(),
        content_type: content_type.cast_const(),
    }
}

fn load() -> Result<Wayland, String> {
    // SAFETY: loading a system library by soname; it stays loaded for the
    // life of the process.
    let lib = unsafe {
        libc::dlopen(
            c"libwayland-client.so.0".as_ptr(),
            libc::RTLD_NOW | libc::RTLD_LOCAL,
        )
    };
    if lib.is_null() {
        return Err(NOT_FOUND.into());
    }
    let sym = |name: &CStr| {
        // SAFETY: `lib` is a live handle; `name` is NUL-terminated.
        let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
        if p.is_null() {
            Err(format!(
                "libwayland-client.so.0 has no {}",
                name.to_string_lossy()
            ))
        } else {
            Ok(p)
        }
    };
    unsafe fn function<F>(p: *mut c_void) -> F {
        assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
        // SAFETY: the caller's contract: `p` is a function of type `F`.
        unsafe { std::mem::transmute_copy(&p) }
    }

    let wl_registry_interface = sym(c"wl_registry_interface")?.cast::<WlInterface>();
    let wl_compositor_interface = sym(c"wl_compositor_interface")?.cast::<WlInterface>();
    let wl_surface_interface = sym(c"wl_surface_interface")?.cast::<WlInterface>();
    let wl_seat_interface = sym(c"wl_seat_interface")?.cast::<WlInterface>();
    let wl_keyboard_interface = sym(c"wl_keyboard_interface")?.cast::<WlInterface>();
    let wl_pointer_interface = sym(c"wl_pointer_interface")?.cast::<WlInterface>();
    let wl_output_interface = sym(c"wl_output_interface")?.cast::<WlInterface>();
    let wl_region_interface = sym(c"wl_region_interface")?.cast::<WlInterface>();

    let protocols = build_protocols(
        wl_surface_interface,
        wl_seat_interface,
        wl_pointer_interface,
        wl_output_interface,
        wl_region_interface,
    );

    // SAFETY: each symbol is libwayland-client's function of that name,
    // verified against wayland-client-core.h.
    unsafe {
        Ok(Wayland {
            display_connect: function(sym(c"wl_display_connect")?),
            display_disconnect: function(sym(c"wl_display_disconnect")?),
            display_get_fd: function(sym(c"wl_display_get_fd")?),
            display_flush: function(sym(c"wl_display_flush")?),
            display_roundtrip_queue: function(sym(c"wl_display_roundtrip_queue")?),
            display_dispatch_queue_pending: function(sym(c"wl_display_dispatch_queue_pending")?),
            display_prepare_read_queue: function(sym(c"wl_display_prepare_read_queue")?),
            display_read_events: function(sym(c"wl_display_read_events")?),
            display_cancel_read: function(sym(c"wl_display_cancel_read")?),
            display_get_error: function(sym(c"wl_display_get_error")?),
            display_create_queue: function(sym(c"wl_display_create_queue")?),
            event_queue_destroy: function(sym(c"wl_event_queue_destroy")?),
            proxy_create_wrapper: function(sym(c"wl_proxy_create_wrapper")?),
            proxy_wrapper_destroy: function(sym(c"wl_proxy_wrapper_destroy")?),
            proxy_set_queue: function(sym(c"wl_proxy_set_queue")?),
            proxy_get_version: function(sym(c"wl_proxy_get_version")?),
            proxy_destroy: function(sym(c"wl_proxy_destroy")?),
            proxy_add_dispatcher: function(sym(c"wl_proxy_add_dispatcher")?),
            proxy_marshal_array_flags: function(sym(c"wl_proxy_marshal_array_flags")?),
            wl_registry_interface,
            wl_compositor_interface,
            wl_surface_interface,
            wl_seat_interface,
            wl_keyboard_interface,
            wl_pointer_interface,
            wl_output_interface,
            protocols,
        })
    }
}

fn fixed_to_f64(f: i32) -> f64 {
    f64::from(f) / 256.0
}

fn fixed_to_i32(f: i32) -> i32 {
    f / 256
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Close,
    ToggleFullscreen,
}

/// Commands queued from other threads and executed on the Wayland event thread
/// so all Wayland proxies stay owned by one thread.
enum PendingOp {
    Map,
    HideCursor(bool),
    SetPointerLocked(bool),
    CursorHint(i32, i32),
    SetPointerConfined(bool),
    SetFullscreen(bool),
    RequestClose,
}

fn fit_within((w, h): (u32, u32), (bw, bh): (u32, u32)) -> (u32, u32) {
    let scale = f64::min(
        f64::from(bw) / f64::from(w.max(1)),
        f64::from(bh) / f64::from(h.max(1)),
    );
    (
        ((f64::from(w) * scale).round() as u32).clamp(1, bw.max(1)),
        ((f64::from(h) * scale).round() as u32).clamp(1, bh.max(1)),
    )
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Output {
    id: usize,
    name: Option<String>,
    mode: Option<(u32, u32)>,
    transform: i32,
    scale: i32,
}

impl Output {
    /// The output's size in pixels as the desktop shows it: the mode, turned for 90 and 270
    /// degrees (a portrait monitor is driven at 1920x1080 and shows 1080x1920).
    fn pixels(&self) -> Option<(u32, u32)> {
        self.mode.map(|(w, h)| {
            if self.transform & 1 == 1 {
                (h, w)
            } else {
                (w, h)
            }
        })
    }
}

fn shows_at_scale((pw, ph): (u32, u32), (lw, lh): (u32, u32)) -> bool {
    let cross = (u64::from(pw) * u64::from(lh)).abs_diff(u64::from(ph) * u64::from(lw));
    pw >= lw && ph >= lh && cross <= u64::from(pw.max(ph))
}

struct WindowState {
    outputs: Vec<Output>,
    wanted_output: Option<String>,
    entered: Option<usize>,
    logical: Option<(u32, u32)>,
    client_width: u32,
    client_height: u32,
    pending_width: i32,
    pending_height: i32,
    configured: bool,
    asked_size: (u32, u32),
    compositor_size: Option<(u32, u32)>,
    fullscreen: bool,
    has_viewport: bool,
    preferred_scale: Option<u32>,
    destination: Option<(u32, u32)>,
    destination_sent: Option<(u32, u32)>,
    keyboard_focus: bool,
    keys_down: Vec<u32>,
    pointer_entered: bool,
    pointer_enter_serial: u32,
    pointer_x: i32,
    pointer_y: i32,
    pointer_last_f: Option<(f64, f64)>,
    buttons: [bool; 3],
    side: [bool; 2],
    wheel: i32,
    scroll: f64,
    frame_discrete: bool,
    cursor_hidden: bool,
    pointer_locked: bool,
    has_relative_pointer: bool,
    rel_dx: f64,
    rel_dy: f64,
    events: VecDeque<Event>,
}

impl WindowState {
    fn new() -> Self {
        Self {
            outputs: Vec::new(),
            wanted_output: None,
            entered: None,
            logical: None,
            client_width: 0,
            client_height: 0,
            pending_width: 0,
            pending_height: 0,
            configured: false,
            asked_size: (0, 0),
            compositor_size: None,
            fullscreen: false,
            has_viewport: false,
            preferred_scale: None,
            destination: None,
            destination_sent: None,
            keyboard_focus: false,
            keys_down: Vec::new(),
            pointer_entered: false,
            pointer_enter_serial: 0,
            pointer_x: 0,
            pointer_y: 0,
            pointer_last_f: None,
            buttons: [false; 3],
            side: [false; 2],
            wheel: 0,
            scroll: 0.0,
            frame_discrete: false,
            cursor_hidden: false,
            pointer_locked: false,
            has_relative_pointer: false,
            rel_dx: 0.0,
            rel_dy: 0.0,
            events: VecDeque::new(),
        }
    }

    fn set_initial_size(&mut self, width: u16, height: u16) {
        self.client_width = u32::from(width.max(1));
        self.client_height = u32::from(height.max(1));
        self.asked_size = (u32::from(width.max(1)), u32::from(height.max(1)));
        self.pending_width = 0;
        self.pending_height = 0;
        self.configured = false;
    }

    fn size_line(&self) -> String {
        fn size(size: Option<(u32, u32)>) -> String {
            size.map_or_else(|| "none".to_string(), |(w, h)| format!("{w}x{h}"))
        }
        format!(
            "asked={}x{} compositor={} screen={}",
            self.asked_size.0,
            self.asked_size.1,
            size(self.compositor_size),
            size(self.named_output().or(self.outputs.first()).and_then(Output::pixels)),
        )
    }

    fn output_mut(&mut self, id: usize) -> &mut Output {
        if let Some(at) = self.outputs.iter().position(|o| o.id == id) {
            return &mut self.outputs[at];
        }
        self.outputs.push(Output {
            id,
            scale: 1,
            ..Output::default()
        });
        self.outputs.last_mut().expect("just pushed")
    }

    fn on_output_geometry(&mut self, id: usize, transform: i32) {
        self.output_mut(id).transform = transform;
    }

    fn on_output_mode(&mut self, id: usize, flags: u32, width: i32, height: i32) {
        if flags & WL_OUTPUT_MODE_CURRENT == 0 || width <= 0 || height <= 0 {
            return;
        }
        self.output_mut(id).mode = Some((width as u32, height as u32));
    }

    fn on_output_scale(&mut self, id: usize, scale: i32) {
        self.output_mut(id).scale = scale;
    }

    fn on_output_name(&mut self, id: usize, name: String) {
        self.output_mut(id).name = Some(name);
    }

    fn named_output(&self) -> Option<&Output> {
        let wanted = self.wanted_output.as_deref()?;
        self.outputs
            .iter()
            .find(|o| o.name.as_deref() == Some(wanted))
    }

    fn screen_size(&self) -> (u16, u16) {
        self.named_output()
            .or(self.outputs.first())
            .and_then(Output::pixels)
            .map_or((1920, 1080), |(w, h)| {
                (
                    w.min(u32::from(u16::MAX)) as u16,
                    h.min(u32::from(u16::MAX)) as u16,
                )
            })
    }

    fn fullscreen_pixels(&self, logical: (u32, u32)) -> Option<(u32, u32)> {
        if let Some(named) = self.named_output() {
            return named.pixels();
        }
        if let Some(entered) = self
            .entered
            .and_then(|id| self.outputs.iter().find(|o| o.id == id))
        {
            return entered.pixels();
        }
        let mut fits = self
            .outputs
            .iter()
            .filter_map(Output::pixels)
            .filter(|&p| shows_at_scale(p, logical));
        let first = fits.next()?;
        fits.all(|p| p == first).then_some(first)
    }

    fn size_for(&mut self, configured: (u32, u32)) {
        let scale = self.windowed_scale();
        if scale > 120 {
            let pixels = |l: u32| ((u64::from(l) * u64::from(scale) + 60) / 120) as u32;
            self.client_width = pixels(configured.0);
            self.client_height = pixels(configured.1);
            self.destination = Some(configured);
            return;
        }
        let scaled_ok = self.fullscreen && self.has_viewport;
        let bound = if scaled_ok {
            self.logical = Some(configured);
            self.fullscreen_pixels(configured).unwrap_or(configured)
        } else {
            configured
        };
        let (w, h) = bound;
        self.client_width = w;
        self.client_height = h;
        let scaled = scaled_ok && (w, h) != configured;
        self.destination = scaled.then(|| fit_within((w, h), configured));
    }

    fn screen_scale(&self) -> u32 {
        self.named_output()
            .or(self.outputs.first())
            .map_or(1, |o| o.scale.max(1) as u32)
    }

    fn windowed_scale(&self) -> u32 {
        if self.has_viewport && !self.fullscreen {
            self.preferred_scale.unwrap_or_else(|| self.screen_scale() * 120)
        } else {
            120
        }
    }

    fn on_preferred_scale(&mut self, scale: u32) -> bool {
        self.preferred_scale = (scale > 0).then_some(scale);
        if self.fullscreen || !self.configured {
            return false;
        }
        let before = (self.client_width, self.client_height, self.destination);
        match self.compositor_size {
            Some(configured) => self.size_for(configured),
            None => self.destination = self.windowed_destination(),
        }
        before != (self.client_width, self.client_height, self.destination)
            || self.destination != self.destination_sent
    }

    /// down, so the surface never shows larger than the buffer's pixels (a size of 1 stays 1).
    fn windowed_destination(&self) -> Option<(u32, u32)> {
        let scale = u64::from(self.windowed_scale());
        if scale <= 120 {
            return None;
        }
        let logical = |p: u32| ((u64::from(p) * 120 / scale) as u32).max(1);
        Some((logical(self.client_width), logical(self.client_height)))
    }

    fn on_surface_enter(&mut self, id: usize) -> bool {
        self.entered = Some(id);
        let Some(logical) = self.logical.filter(|_| self.fullscreen && self.configured) else {
            return false;
        };
        let before = (self.client_width, self.client_height, self.destination);
        self.size_for(logical);
        before != (self.client_width, self.client_height, self.destination)
    }

    fn describe_output(&self, id: usize) -> String {
        let Some(o) = self.outputs.iter().find(|o| o.id == id) else {
            return "?".into();
        };
        let (w, h) = o.pixels().unwrap_or((0, 0));
        format!(
            "{} {w}x{h} scale {}",
            o.name.as_deref().unwrap_or("?"),
            o.scale
        )
    }

    fn describe_outputs(&self) -> (String, String) {
        let all = self
            .outputs
            .iter()
            .map(|o| self.describe_output(o.id))
            .collect::<Vec<_>>()
            .join(", ");
        let chosen = match (self.wanted_output.as_deref(), self.named_output()) {
            (Some(_), Some(o)) => self.describe_output(o.id),
            (Some(wanted), None) => {
                format!("{wanted} is not one of them: the compositor chooses")
            }
            (None, _) => "the compositor chooses (display.monitor not set)".into(),
        };
        (all, chosen)
    }

    fn on_surface_leave(&mut self, id: usize) {
        if self.entered == Some(id) {
            self.entered = None;
        }
    }

    fn on_toplevel_configure(&mut self, width: i32, height: i32) {
        self.pending_width = width;
        self.pending_height = height;
    }

    fn on_surface_configure(&mut self) -> (u32, u32) {
        if self.pending_width > 0 && self.pending_height > 0 {
            let configured = (self.pending_width as u32, self.pending_height as u32);
            self.compositor_size = Some(configured);
            self.size_for(configured);
        } else if !self.fullscreen {
            self.destination = self.windowed_destination();
        }
        self.pending_width = 0;
        self.pending_height = 0;
        self.configured = true;
        (self.client_width, self.client_height)
    }

    fn take_destination_change(&mut self) -> Option<Option<(u32, u32)>> {
        (self.destination != self.destination_sent).then(|| {
            self.destination_sent = self.destination;
            self.destination
        })
    }

    fn on_toplevel_close(&mut self) {
        self.events.push_back(Event::Close);
    }

    fn on_keyboard_enter(&mut self, pressed_evdev: &[u32]) {
        self.keyboard_focus = true;
        self.keys_down.clear();
        self.keys_down.extend_from_slice(pressed_evdev);
        self.keys_down.sort_unstable();
        self.keys_down.dedup();
    }

    fn on_keyboard_leave(&mut self) {
        self.keyboard_focus = false;
        self.keys_down.clear();
    }

    fn display_awake(&self) -> bool {
        self.keyboard_focus
    }

    fn on_keyboard_key(&mut self, evdev: u32, state: u32) {
        if state == WL_KEYBOARD_KEY_STATE_RELEASED {
            self.keys_down.retain(|&k| k != evdev);
        } else if !self.keys_down.contains(&evdev) {
            self.keys_down.push(evdev);
            if evdev == 28 && (self.keys_down.contains(&56) || self.keys_down.contains(&100)) {
                self.events.push_back(Event::ToggleFullscreen);
            }
        }
    }

    fn on_pointer_enter(&mut self, serial: u32, sx: i32, sy: i32) {
        self.pointer_entered = true;
        self.pointer_enter_serial = serial;
        self.pointer_x = fixed_to_i32(sx);
        self.pointer_y = fixed_to_i32(sy);
        self.pointer_last_f = Some((fixed_to_f64(sx), fixed_to_f64(sy)));
    }

    fn on_pointer_leave(&mut self) {
        self.pointer_entered = false;
        self.pointer_last_f = None;
        if !self.pointer_locked {
            self.buttons = [false; 3];
            self.side = [false; 2];
        }
    }

    fn on_pointer_motion(&mut self, sx: i32, sy: i32) {
        let fx = fixed_to_f64(sx);
        let fy = fixed_to_f64(sy);
        if self.pointer_locked
            && !self.has_relative_pointer
            && let Some((lx, ly)) = self.pointer_last_f
        {
            self.rel_dx += fx - lx;
            self.rel_dy += fy - ly;
        }
        self.pointer_last_f = Some((fx, fy));
        self.pointer_x = fixed_to_i32(sx);
        self.pointer_y = fixed_to_i32(sy);
    }

    fn on_pointer_button(&mut self, button: u32, state: u32) {
        let pressed = state == WL_POINTER_BUTTON_STATE_PRESSED;
        match button {
            BTN_LEFT => self.buttons[0] = pressed,
            BTN_RIGHT => self.buttons[1] = pressed,
            BTN_MIDDLE => self.buttons[2] = pressed,
            BTN_SIDE | BTN_BACK => self.side[0] = pressed,
            BTN_EXTRA | BTN_FORWARD => self.side[1] = pressed,
            _ => {}
        }
    }

    fn on_pointer_axis_discrete(&mut self, axis: u32, discrete: i32) {
        if axis == WL_POINTER_AXIS_VERTICAL_SCROLL {
            self.frame_discrete = true;
            self.wheel = self.wheel.saturating_sub(discrete);
        }
    }

    /// `wl_pointer.axis`: scroll distance, down positive; a notch per [`SCROLL_PER_NOTCH`] when no
    /// `axis_discrete` came in the same frame (a touchpad, or a compositor that sends none).
    fn on_pointer_axis(&mut self, axis: u32, value: i32) {
        if axis != WL_POINTER_AXIS_VERTICAL_SCROLL || self.frame_discrete {
            return;
        }
        self.scroll += fixed_to_f64(value);
        let notches = (self.scroll / SCROLL_PER_NOTCH).trunc();
        self.scroll -= notches * SCROLL_PER_NOTCH;
        self.wheel = self.wheel.saturating_sub(notches as i32);
    }

    fn on_pointer_frame(&mut self) {
        self.frame_discrete = false;
    }

    fn take_wheel(&mut self) -> i32 {
        std::mem::take(&mut self.wheel)
    }

    fn on_relative_motion(&mut self, dx_unaccel: i32, dy_unaccel: i32) {
        if self.pointer_locked {
            self.rel_dx += fixed_to_f64(dx_unaccel);
            self.rel_dy += fixed_to_f64(dy_unaccel);
        }
    }

    fn set_pointer_locked(&mut self, locked: bool) {
        self.pointer_locked = locked;
        self.cursor_hidden = locked;
        self.rel_dx = 0.0;
        self.rel_dy = 0.0;
    }

    fn take_pointer_delta(&mut self) -> (i32, i32) {
        let ix = self.rel_dx.trunc() as i32;
        let iy = self.rel_dy.trunc() as i32;
        self.rel_dx -= f64::from(ix);
        self.rel_dy -= f64::from(iy);
        (ix, iy)
    }

    fn pointer_snapshot(&self) -> Option<Pointer> {
        if self.client_width == 0 || self.client_height == 0 {
            return None;
        }
        // The pointer is in surface coordinates: with a viewport destination, the surface is that
        // size, not the client's.
        let (width, height) = self
            .destination_sent
            .unwrap_or((self.client_width, self.client_height));
        Some(Pointer {
            x: self.pointer_x,
            y: self.pointer_y,
            width: width as i32,
            height: height as i32,
            buttons: self.buttons,
            side: self.side,
            same_screen: self.pointer_entered,
        })
    }
}

/// Wayland proxies owned by the connection (mutated only during `open`/
/// `create_window` before the event thread starts, and solely by the event
/// thread afterwards).
struct Proxies {
    registry: *mut WlProxy,
    compositor: *mut WlProxy,
    xdg_wm_base: *mut WlProxy,
    decoration_manager: *mut WlProxy,
    relative_pointer_manager: *mut WlProxy,
    pointer_constraints: *mut WlProxy,
    cursor_shape_manager: *mut WlProxy,
    idle_inhibit_manager: *mut WlProxy,
    viewporter: *mut WlProxy,
    fractional_scale_manager: *mut WlProxy,
    content_type_manager: *mut WlProxy,
    seat: *mut WlProxy,
    outputs: Vec<*mut WlProxy>,
    keyboard: *mut WlProxy,
    pointer: *mut WlProxy,
    relative_pointer: *mut WlProxy,
    cursor_shape_device: *mut WlProxy,
    idle_inhibitor: *mut WlProxy,
    locked_pointer: *mut WlProxy,
    confined_pointer: *mut WlProxy,
    surface: *mut WlProxy,
    xdg_surface: *mut WlProxy,
    xdg_toplevel: *mut WlProxy,
    decoration: *mut WlProxy,
    viewport: *mut WlProxy,
    fractional_scale: *mut WlProxy,
    content_type: *mut WlProxy,
}

impl Proxies {
    fn new() -> Self {
        Self {
            registry: ptr::null_mut(),
            compositor: ptr::null_mut(),
            xdg_wm_base: ptr::null_mut(),
            decoration_manager: ptr::null_mut(),
            relative_pointer_manager: ptr::null_mut(),
            pointer_constraints: ptr::null_mut(),
            cursor_shape_manager: ptr::null_mut(),
            idle_inhibit_manager: ptr::null_mut(),
            viewporter: ptr::null_mut(),
            fractional_scale_manager: ptr::null_mut(),
            content_type_manager: ptr::null_mut(),
            seat: ptr::null_mut(),
            outputs: Vec::new(),
            keyboard: ptr::null_mut(),
            pointer: ptr::null_mut(),
            relative_pointer: ptr::null_mut(),
            cursor_shape_device: ptr::null_mut(),
            idle_inhibitor: ptr::null_mut(),
            locked_pointer: ptr::null_mut(),
            confined_pointer: ptr::null_mut(),
            surface: ptr::null_mut(),
            xdg_surface: ptr::null_mut(),
            xdg_toplevel: ptr::null_mut(),
            decoration: ptr::null_mut(),
            viewport: ptr::null_mut(),
            fractional_scale: ptr::null_mut(),
            content_type: ptr::null_mut(),
        }
    }
}

/// Heap-pinned shared data whose address is passed as `dispatcher_data` to
/// `libwayland-client`. Never moved while `Display` is alive.
struct Inner {
    wl: &'static Wayland,
    proxies: Mutex<Proxies>,
    state: Mutex<WindowState>,
    configured_cv: Condvar,
    client_size_packed: AtomicU64,
    pending_ops: Mutex<VecDeque<PendingOp>>,
    event_loop_running: AtomicBool,
    wake_fd: c_int,
}

impl Inner {
    fn pack_size(w: u32, h: u32) -> u64 {
        (u64::from(w) << 32) | u64::from(h)
    }

    fn fullscreen_output(&self) -> *mut WlProxy {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .named_output()
            .map_or(ptr::null_mut(), |o| o.id as *mut WlProxy)
    }

    fn store_client_size(&self, w: u32, h: u32) {
        self.client_size_packed
            .store(Self::pack_size(w, h), Ordering::Release);
    }

    fn wake(&self) {
        let one = 1u64;
        // SAFETY: `wake_fd` is a valid non-blocking eventfd.
        let _ = unsafe { libc::write(self.wake_fd, (&raw const one).cast(), size_of::<u64>()) };
    }

    /// Destroys a proxy via a destructor request (`opcode`) if its version is
    /// at least `since`, otherwise via `wl_proxy_destroy`.
    unsafe fn destroy_proxy(&self, proxy: *mut WlProxy, release_opcode: Option<(u32, u32)>) {
        if proxy.is_null() {
            return;
        }
        // SAFETY: `proxy` is a live wl_proxy owned by `self`.
        unsafe {
            let version = (self.wl.proxy_get_version)(proxy);
            if let Some((opcode, since)) = release_opcode
                && version >= since
            {
                (self.wl.proxy_marshal_array_flags)(
                    proxy,
                    opcode,
                    ptr::null(),
                    version,
                    WL_MARSHAL_FLAG_DESTROY,
                    ptr::null_mut(),
                );
            } else {
                (self.wl.proxy_destroy)(proxy);
            }
        }
    }

    unsafe fn attach_pointer_extensions(&self, proxies: &mut Proxies) {
        let self_ptr = ptr::from_ref(self).cast::<c_void>();
        if proxies.pointer.is_null() {
            return;
        }
        // SAFETY: all non-null proxies are live and bound on our queue.
        unsafe {
            if proxies.relative_pointer.is_null() && !proxies.relative_pointer_manager.is_null() {
                let mut args = [
                    WlArgument { o: ptr::null_mut() },
                    WlArgument { o: proxies.pointer },
                ];
                let version = (self.wl.proxy_get_version)(proxies.relative_pointer_manager);
                let rp = (self.wl.proxy_marshal_array_flags)(
                    proxies.relative_pointer_manager,
                    ZWP_RELATIVE_POINTER_MANAGER_V1_GET_RELATIVE_POINTER,
                    self.wl.protocols.relative_pointer,
                    version,
                    0,
                    args.as_mut_ptr(),
                );
                if !rp.is_null() {
                    (self.wl.proxy_add_dispatcher)(
                        rp,
                        dispatch_relative_pointer,
                        self_ptr,
                        self_ptr.cast_mut(),
                    );
                    proxies.relative_pointer = rp;
                    self.state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .has_relative_pointer = true;
                }
            }
            if proxies.cursor_shape_device.is_null() && !proxies.cursor_shape_manager.is_null() {
                let mut args = [
                    WlArgument { o: ptr::null_mut() },
                    WlArgument { o: proxies.pointer },
                ];
                let version = (self.wl.proxy_get_version)(proxies.cursor_shape_manager);
                let dev = (self.wl.proxy_marshal_array_flags)(
                    proxies.cursor_shape_manager,
                    WP_CURSOR_SHAPE_MANAGER_V1_GET_POINTER,
                    self.wl.protocols.cursor_shape_device,
                    version,
                    0,
                    args.as_mut_ptr(),
                );
                if !dev.is_null() {
                    proxies.cursor_shape_device = dev;
                }
            }
        }
    }

    unsafe fn apply_cursor_visibility(&self, hidden: bool) {
        let (entered, serial) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.pointer_entered, st.pointer_enter_serial)
        };
        if !entered {
            return;
        }
        let (pointer, cursor_shape_device) = {
            let p = self.proxies.lock().unwrap_or_else(|e| e.into_inner());
            (p.pointer, p.cursor_shape_device)
        };
        if pointer.is_null() {
            return;
        }
        // SAFETY: `pointer` (and optional `cursor_shape_device`) are live proxies
        // called on the event thread.
        unsafe {
            if hidden {
                let mut args = [
                    WlArgument { u: serial },
                    WlArgument { o: ptr::null_mut() },
                    WlArgument { i: 0 },
                    WlArgument { i: 0 },
                ];
                let version = (self.wl.proxy_get_version)(pointer);
                (self.wl.proxy_marshal_array_flags)(
                    pointer,
                    WL_POINTER_SET_CURSOR,
                    ptr::null(),
                    version,
                    0,
                    args.as_mut_ptr(),
                );
            } else if !cursor_shape_device.is_null() {
                let mut args = [
                    WlArgument { u: serial },
                    WlArgument {
                        u: WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_DEFAULT,
                    },
                ];
                let version = (self.wl.proxy_get_version)(cursor_shape_device);
                (self.wl.proxy_marshal_array_flags)(
                    cursor_shape_device,
                    WP_CURSOR_SHAPE_DEVICE_V1_SET_SHAPE,
                    ptr::null(),
                    version,
                    0,
                    args.as_mut_ptr(),
                );
            }
        }
    }

    /// (`zwp_locked_pointer_v1.set_cursor_position_hint`): double-buffered, it takes effect at the
    /// surface's next commit (the next present), so a release must come after one. Nothing
    /// without a lock.
    unsafe fn apply_cursor_hint(&self, x: i32, y: i32) {
        let proxies = self.proxies.lock().unwrap_or_else(|e| e.into_inner());
        if proxies.locked_pointer.is_null() {
            return;
        }
        let mut args = [WlArgument { f: x }, WlArgument { f: y }];
        // SAFETY: the lock proxy is owned by this (the event) thread.
        unsafe {
            let version = (self.wl.proxy_get_version)(proxies.locked_pointer);
            (self.wl.proxy_marshal_array_flags)(
                proxies.locked_pointer,
                ZWP_LOCKED_POINTER_V1_SET_CURSOR_POSITION_HINT,
                ptr::null(),
                version,
                0,
                args.as_mut_ptr(),
            );
        }
    }

    /// the whole surface), or ends that. A pointer takes one constraint at a time: a lock is let go
    /// first. On the event thread.
    unsafe fn apply_pointer_confine(&self, confined: bool) {
        let self_ptr = ptr::from_ref(self).cast::<c_void>();
        // SAFETY: proxies are mutated only on the event thread.
        unsafe {
            let mut proxies = self.proxies.lock().unwrap_or_else(|e| e.into_inner());
            if confined {
                if !proxies.locked_pointer.is_null() {
                    let lp = std::mem::replace(&mut proxies.locked_pointer, ptr::null_mut());
                    self.destroy_proxy(lp, Some((ZWP_LOCKED_POINTER_V1_DESTROY, 1)));
                }
                if proxies.confined_pointer.is_null()
                    && !proxies.pointer_constraints.is_null()
                    && !proxies.surface.is_null()
                    && !proxies.pointer.is_null()
                {
                    let mut args = [
                        WlArgument { o: ptr::null_mut() },
                        WlArgument { o: proxies.surface },
                        WlArgument { o: proxies.pointer },
                        WlArgument { o: ptr::null_mut() },
                        WlArgument {
                            u: ZWP_POINTER_CONSTRAINTS_V1_LIFETIME_PERSISTENT,
                        },
                    ];
                    let version = (self.wl.proxy_get_version)(proxies.pointer_constraints);
                    let cp = (self.wl.proxy_marshal_array_flags)(
                        proxies.pointer_constraints,
                        ZWP_POINTER_CONSTRAINTS_V1_CONFINE_POINTER,
                        self.wl.protocols.confined_pointer,
                        version,
                        0,
                        args.as_mut_ptr(),
                    );
                    if !cp.is_null() {
                        (self.wl.proxy_add_dispatcher)(
                            cp,
                            dispatch_confined_pointer,
                            self_ptr,
                            self_ptr.cast_mut(),
                        );
                        proxies.confined_pointer = cp;
                    }
                }
                drop(proxies);
                self.apply_cursor_visibility(false);
            } else if !proxies.confined_pointer.is_null() {
                let cp = std::mem::replace(&mut proxies.confined_pointer, ptr::null_mut());
                self.destroy_proxy(cp, Some((ZWP_CONFINED_POINTER_V1_DESTROY, 1)));
            }
        }
    }

    /// visibility on the event thread. A confinement is ended first (one constraint at a time).
    unsafe fn apply_pointer_lock(&self, locked: bool) {
        let self_ptr = ptr::from_ref(self).cast::<c_void>();
        // SAFETY: proxies are mutated only on the event thread.
        unsafe {
            let mut proxies = self.proxies.lock().unwrap_or_else(|e| e.into_inner());
            if locked && !proxies.confined_pointer.is_null() {
                let cp = std::mem::replace(&mut proxies.confined_pointer, ptr::null_mut());
                self.destroy_proxy(cp, Some((ZWP_CONFINED_POINTER_V1_DESTROY, 1)));
            }
            if locked {
                if proxies.locked_pointer.is_null()
                    && !proxies.pointer_constraints.is_null()
                    && !proxies.surface.is_null()
                    && !proxies.pointer.is_null()
                {
                    let mut args = [
                        WlArgument { o: ptr::null_mut() },
                        WlArgument { o: proxies.surface },
                        WlArgument { o: proxies.pointer },
                        WlArgument { o: ptr::null_mut() },
                        WlArgument {
                            u: ZWP_POINTER_CONSTRAINTS_V1_LIFETIME_PERSISTENT,
                        },
                    ];
                    let version = (self.wl.proxy_get_version)(proxies.pointer_constraints);
                    let lp = (self.wl.proxy_marshal_array_flags)(
                        proxies.pointer_constraints,
                        ZWP_POINTER_CONSTRAINTS_V1_LOCK_POINTER,
                        self.wl.protocols.locked_pointer,
                        version,
                        0,
                        args.as_mut_ptr(),
                    );
                    if !lp.is_null() {
                        (self.wl.proxy_add_dispatcher)(
                            lp,
                            dispatch_locked_pointer,
                            self_ptr,
                            self_ptr.cast_mut(),
                        );
                        proxies.locked_pointer = lp;
                    }
                }
            } else if !proxies.locked_pointer.is_null() {
                let lp = std::mem::replace(&mut proxies.locked_pointer, ptr::null_mut());
                self.destroy_proxy(lp, Some((ZWP_LOCKED_POINTER_V1_DESTROY, 1)));
            }
            drop(proxies);
            self.apply_cursor_visibility(locked);
        }
    }

    /// # Safety
    /// On the event thread (or the standalone map), with the viewport live.
    unsafe fn commit_configure(&self) {
        let (w, h, destination) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let (w, h) = state.on_surface_configure();
            self.configured_cv.notify_all();
            (w, h, state.take_destination_change())
        };
        if let Some(destination) = destination {
            // SAFETY: the caller's.
            unsafe { self.set_destination(destination) };
        }
        self.store_client_size(w, h);
    }

    /// Sets the surface's `wp_viewport` destination, or unsets it (-1, -1): the compositor scales
    /// the client-size buffer to it from the next commit (the next present).
    unsafe fn set_destination(&self, destination: Option<(u32, u32)>) {
        let viewport = self
            .proxies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .viewport;
        if viewport.is_null() {
            return;
        }
        let (w, h) = destination.map_or((-1, -1), |(w, h)| (w as i32, h as i32));
        // SAFETY: `viewport` is a live `wp_viewport`.
        unsafe {
            let mut args = [WlArgument { i: w }, WlArgument { i: h }];
            (self.wl.proxy_marshal_array_flags)(
                viewport,
                WP_VIEWPORT_SET_DESTINATION,
                ptr::null(),
                (self.wl.proxy_get_version)(viewport),
                0,
                args.as_mut_ptr(),
            );
        }
        tracing::info!(
            destination = ?destination,
            "native Wayland window: the picture is scaled to the surface size (wp_viewport)"
        );
    }

    unsafe fn apply_fullscreen(&self, fullscreen: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).fullscreen = fullscreen;
        let toplevel = self
            .proxies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .xdg_toplevel;
        if toplevel.is_null() {
            return;
        }
        // SAFETY: `toplevel` is a live `xdg_toplevel` on the event thread.
        unsafe {
            let version = (self.wl.proxy_get_version)(toplevel);
            if fullscreen {
                let mut args = [WlArgument {
                    o: self.fullscreen_output(),
                }];
                (self.wl.proxy_marshal_array_flags)(
                    toplevel,
                    XDG_TOPLEVEL_SET_FULLSCREEN,
                    ptr::null(),
                    version,
                    0,
                    args.as_mut_ptr(),
                );
            } else {
                (self.wl.proxy_marshal_array_flags)(
                    toplevel,
                    XDG_TOPLEVEL_UNSET_FULLSCREEN,
                    ptr::null(),
                    version,
                    0,
                    ptr::null_mut(),
                );
            }
        }
    }

    unsafe fn apply_idle_inhibit(&self, active: bool) {
        let mut proxies = self.proxies.lock().unwrap_or_else(|e| e.into_inner());
        if !active {
            let inhibitor = std::mem::replace(&mut proxies.idle_inhibitor, ptr::null_mut());
            if !inhibitor.is_null() {
                // SAFETY: the inhibitor was created here and lives on this thread.
                unsafe { self.destroy_proxy(inhibitor, Some((ZWP_IDLE_INHIBITOR_V1_DESTROY, 1))) };
                tracing::info!("display stays on: released (idle inhibitor destroyed)");
            }
            return;
        }
        if !proxies.idle_inhibitor.is_null()
            || proxies.idle_inhibit_manager.is_null()
            || proxies.surface.is_null()
        {
            return;
        }
        // SAFETY: the manager and the title's surface are live proxies here.
        unsafe {
            let mut args = [
                WlArgument { o: ptr::null_mut() },
                WlArgument { o: proxies.surface },
            ];
            let version = (self.wl.proxy_get_version)(proxies.idle_inhibit_manager);
            let inhibitor = (self.wl.proxy_marshal_array_flags)(
                proxies.idle_inhibit_manager,
                ZWP_IDLE_INHIBIT_MANAGER_V1_CREATE_INHIBITOR,
                self.wl.protocols.idle_inhibitor,
                version,
                0,
                args.as_mut_ptr(),
            );
            if !inhibitor.is_null() {
                proxies.idle_inhibitor = inhibitor;
                tracing::info!("display stays on: held (idle inhibitor armed)");
            }
        }
    }

    unsafe fn commit_surface(&self) {
        let surface = self
            .proxies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .surface;
        if surface.is_null() {
            return;
        }
        // SAFETY: `surface` is a live `wl_surface`.
        unsafe {
            let version = (self.wl.proxy_get_version)(surface);
            (self.wl.proxy_marshal_array_flags)(
                surface,
                WL_SURFACE_COMMIT,
                ptr::null(),
                version,
                0,
                ptr::null_mut(),
            );
        }
    }

    fn process_pending_ops(&self) {
        let ops: Vec<PendingOp> = self
            .pending_ops
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for op in ops {
            match op {
                PendingOp::Map => {
                    // SAFETY: runs on the event thread owning the proxies.
                    unsafe { self.commit_surface() };
                }
                PendingOp::HideCursor(hidden) => {
                    // SAFETY: runs on the event thread owning the proxies.
                    unsafe { self.apply_cursor_visibility(hidden) };
                }
                PendingOp::SetPointerLocked(locked) => {
                    // SAFETY: runs on the event thread owning the proxies.
                    unsafe { self.apply_pointer_lock(locked) };
                }
                PendingOp::CursorHint(x, y) => {
                    // SAFETY: runs on the event thread owning the proxies.
                    unsafe { self.apply_cursor_hint(x, y) };
                }
                PendingOp::SetPointerConfined(confined) => {
                    // SAFETY: runs on the event thread owning the proxies.
                    unsafe { self.apply_pointer_confine(confined) };
                }
                PendingOp::SetFullscreen(fullscreen) => {
                    // SAFETY: runs on the event thread owning the proxies.
                    unsafe { self.apply_fullscreen(fullscreen) };
                }
                PendingOp::RequestClose => {
                    self.state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .on_toplevel_close();
                }
            }
        }
    }
}


unsafe fn inner_from_data<'a>(user_data: *const c_void) -> &'a Inner {
    // SAFETY: `dispatcher_data` is always `&Inner` pinned inside `Display`.
    unsafe { &*user_data.cast::<Inner>() }
}

unsafe extern "C" fn dispatch_registry(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != 0 {
        return 0;
    }
    let inner = unsafe { inner_from_data(user_data) };
    let (name, iface_ptr, version) = unsafe { ((*args).u, (*args.add(1)).s, (*args.add(2)).u) };
    if iface_ptr.is_null() {
        return 0;
    }
    let iface = unsafe { CStr::from_ptr(iface_ptr) }.to_bytes();
    let wl = inner.wl;

    let bind = |interface: *const WlInterface, bind_version: u32| -> *mut WlProxy {
        // SAFETY: `target` is the live `wl_registry`; `interface` is `'static`.
        unsafe {
            let mut bind_args = [
                WlArgument { u: name },
                WlArgument {
                    s: (*interface).name,
                },
                WlArgument { u: bind_version },
                WlArgument { o: ptr::null_mut() },
            ];
            (wl.proxy_marshal_array_flags)(
                target,
                WL_REGISTRY_BIND,
                interface,
                bind_version,
                0,
                bind_args.as_mut_ptr(),
            )
        }
    };

    let mut proxies = inner.proxies.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        match iface {
            b"wl_compositor" if proxies.compositor.is_null() => {
                proxies.compositor = bind(wl.wl_compositor_interface, version.min(4));
            }
            b"xdg_wm_base" if proxies.xdg_wm_base.is_null() => {
                let p = bind(wl.protocols.xdg_wm_base, version.min(1));
                if !p.is_null() {
                    (wl.proxy_add_dispatcher)(
                        p,
                        dispatch_xdg_wm_base,
                        user_data,
                        user_data.cast_mut(),
                    );
                    proxies.xdg_wm_base = p;
                }
            }
            b"zxdg_decoration_manager_v1" if proxies.decoration_manager.is_null() => {
                proxies.decoration_manager = bind(wl.protocols.decoration_manager, version.min(1));
            }
            b"zwp_relative_pointer_manager_v1" if proxies.relative_pointer_manager.is_null() => {
                proxies.relative_pointer_manager =
                    bind(wl.protocols.relative_pointer_manager, version.min(1));
                inner.attach_pointer_extensions(&mut proxies);
            }
            b"zwp_pointer_constraints_v1" if proxies.pointer_constraints.is_null() => {
                proxies.pointer_constraints =
                    bind(wl.protocols.pointer_constraints, version.min(1));
            }
            b"wp_cursor_shape_manager_v1" if proxies.cursor_shape_manager.is_null() => {
                proxies.cursor_shape_manager =
                    bind(wl.protocols.cursor_shape_manager, version.min(1));
                inner.attach_pointer_extensions(&mut proxies);
            }
            b"zwp_idle_inhibit_manager_v1" if proxies.idle_inhibit_manager.is_null() => {
                proxies.idle_inhibit_manager =
                    bind(wl.protocols.idle_inhibit_manager, version.min(1));
            }
            b"wp_viewporter" if proxies.viewporter.is_null() => {
                proxies.viewporter = bind(wl.protocols.viewporter, version.min(1));
            }
            b"wp_fractional_scale_manager_v1" if proxies.fractional_scale_manager.is_null() => {
                proxies.fractional_scale_manager =
                    bind(wl.protocols.fractional_scale_manager, version.min(1));
            }
            b"wp_content_type_manager_v1" if proxies.content_type_manager.is_null() => {
                proxies.content_type_manager =
                    bind(wl.protocols.content_type_manager, version.min(1));
            }
            b"wl_seat" if proxies.seat.is_null() => {
                let p = bind(wl.wl_seat_interface, version.min(5));
                if !p.is_null() {
                    (wl.proxy_add_dispatcher)(p, dispatch_seat, user_data, user_data.cast_mut());
                    proxies.seat = p;
                }
            }
            b"wl_output" => {
                let known = (*wl.wl_output_interface).version.max(1) as u32;
                let p = bind(
                    wl.wl_output_interface,
                    version.min(WL_OUTPUT_NAME_SINCE_VERSION).min(known),
                );
                if !p.is_null() {
                    (wl.proxy_add_dispatcher)(p, dispatch_output, user_data, user_data.cast_mut());
                    proxies.outputs.push(p);
                }
            }
            _ => {}
        }
    }
    0
}

unsafe extern "C" fn dispatch_output(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    let inner = unsafe { inner_from_data(user_data) };
    let id = target as usize;
    let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
    unsafe {
        match opcode {
            WL_OUTPUT_GEOMETRY => state.on_output_geometry(id, (*args.add(7)).i),
            WL_OUTPUT_MODE => {
                state.on_output_mode(id, (*args).u, (*args.add(1)).i, (*args.add(2)).i);
            }
            WL_OUTPUT_SCALE => state.on_output_scale(id, (*args).i),
            WL_OUTPUT_NAME if !(*args).s.is_null() => {
                let name = CStr::from_ptr((*args).s).to_string_lossy().into_owned();
                state.on_output_name(id, name);
            }
            _ => {}
        }
    }
    0
}

unsafe extern "C" fn dispatch_fractional_scale(
    user_data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != WP_FRACTIONAL_SCALE_V1_PREFERRED_SCALE {
        return 0;
    }
    let inner = unsafe { inner_from_data(user_data) };
    let scale = unsafe { (*args).u };
    let changed = {
        let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.preferred_scale == Some(scale) {
            return 0;
        }
        state.on_preferred_scale(scale).then(|| {
            (
                (state.client_width, state.client_height),
                state.take_destination_change(),
            )
        })
    };
    tracing::info!(
        scale = f64::from(scale) / 120.0,
        "native Wayland window: the compositor's preferred scale (wp_fractional_scale_v1)"
    );
    if let Some(((w, h), destination)) = changed {
        if let Some(destination) = destination {
            // SAFETY: on the event thread, the viewport live.
            unsafe { inner.set_destination(destination) };
        }
        inner.store_client_size(w, h);
    }
    0
}

unsafe extern "C" fn dispatch_surface(
    user_data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    let inner = unsafe { inner_from_data(user_data) };
    let output = unsafe { (*args).o } as usize;
    if output == 0 {
        return 0;
    }
    let changed = {
        let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        match opcode {
            WL_SURFACE_ENTER => state.on_surface_enter(output).then(|| {
                let size = (state.client_width, state.client_height);
                (
                    size,
                    state.take_destination_change(),
                    state.describe_output(output),
                )
            }),
            WL_SURFACE_LEAVE => {
                state.on_surface_leave(output);
                None
            }
            _ => None,
        }
    };
    if let Some(((w, h), destination, output)) = changed {
        if let Some(destination) = destination {
            // SAFETY: on the event thread, the viewport live.
            unsafe { inner.set_destination(destination) };
        }
        inner.store_client_size(w, h);
        tracing::info!(
            output,
            client = ?(w, h),
            "native Wayland window: full screen on another output, sized to it"
        );
    }
    0
}

unsafe extern "C" fn dispatch_xdg_wm_base(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != 0 {
        return 0;
    }
    let inner = unsafe { inner_from_data(user_data) };
    let serial = unsafe { (*args).u };
    // SAFETY: respond immediately with `pong(serial)` on the live xdg_wm_base.
    unsafe {
        let mut pong_args = [WlArgument { u: serial }];
        let version = (inner.wl.proxy_get_version)(target);
        (inner.wl.proxy_marshal_array_flags)(
            target,
            XDG_WM_BASE_PONG,
            ptr::null(),
            version,
            0,
            pong_args.as_mut_ptr(),
        );
    }
    0
}

unsafe extern "C" fn dispatch_xdg_surface(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != 0 {
        return 0;
    }
    let inner = unsafe { inner_from_data(user_data) };
    let serial = unsafe { (*args).u };
    // SAFETY: `target` is the live `xdg_surface`.
    unsafe {
        let mut ack_args = [WlArgument { u: serial }];
        let version = (inner.wl.proxy_get_version)(target);
        (inner.wl.proxy_marshal_array_flags)(
            target,
            XDG_SURFACE_ACK_CONFIGURE,
            ptr::null(),
            version,
            0,
            ack_args.as_mut_ptr(),
        );
    }
    // SAFETY: on the event thread (or the standalone map), the viewport live.
    unsafe { inner.commit_configure() };
    0
}

unsafe extern "C" fn dispatch_xdg_toplevel(
    user_data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    let inner = unsafe { inner_from_data(user_data) };
    match opcode {
        0 => {
            let (w, h) = unsafe { ((*args).i, (*args.add(1)).i) };
            inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_toplevel_configure(w, h);
        }
        1 => {
            inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_toplevel_close();
        }
        _ => {}
    }
    0
}

unsafe extern "C" fn dispatch_seat(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != 0 {
        return 0;
    }
    let inner = unsafe { inner_from_data(user_data) };
    let caps = unsafe { (*args).u };
    let wl = inner.wl;
    let mut proxies = inner.proxies.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        let seat_version = (wl.proxy_get_version)(target);
        if caps & WL_SEAT_CAPABILITY_KEYBOARD != 0 {
            if proxies.keyboard.is_null() {
                let mut a = [WlArgument { o: ptr::null_mut() }];
                let kb = (wl.proxy_marshal_array_flags)(
                    target,
                    WL_SEAT_GET_KEYBOARD,
                    wl.wl_keyboard_interface,
                    seat_version,
                    0,
                    a.as_mut_ptr(),
                );
                if !kb.is_null() {
                    (wl.proxy_add_dispatcher)(
                        kb,
                        dispatch_keyboard,
                        user_data,
                        user_data.cast_mut(),
                    );
                    proxies.keyboard = kb;
                }
            }
        } else if !proxies.keyboard.is_null() {
            let kb = std::mem::replace(&mut proxies.keyboard, ptr::null_mut());
            inner.destroy_proxy(
                kb,
                Some((WL_KEYBOARD_RELEASE, WL_KEYBOARD_RELEASE_SINCE_VERSION)),
            );
            inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_keyboard_leave();
        }

        if caps & WL_SEAT_CAPABILITY_POINTER != 0 {
            if proxies.pointer.is_null() {
                let mut a = [WlArgument { o: ptr::null_mut() }];
                let ptr_proxy = (wl.proxy_marshal_array_flags)(
                    target,
                    WL_SEAT_GET_POINTER,
                    wl.wl_pointer_interface,
                    seat_version,
                    0,
                    a.as_mut_ptr(),
                );
                if !ptr_proxy.is_null() {
                    (wl.proxy_add_dispatcher)(
                        ptr_proxy,
                        dispatch_pointer,
                        user_data,
                        user_data.cast_mut(),
                    );
                    proxies.pointer = ptr_proxy;
                    inner.attach_pointer_extensions(&mut proxies);
                }
            }
        } else if !proxies.pointer.is_null() {
            let lp = std::mem::replace(&mut proxies.locked_pointer, ptr::null_mut());
            inner.destroy_proxy(lp, Some((ZWP_LOCKED_POINTER_V1_DESTROY, 1)));
            let cp = std::mem::replace(&mut proxies.confined_pointer, ptr::null_mut());
            inner.destroy_proxy(cp, Some((ZWP_CONFINED_POINTER_V1_DESTROY, 1)));
            let csd = std::mem::replace(&mut proxies.cursor_shape_device, ptr::null_mut());
            inner.destroy_proxy(csd, Some((WP_CURSOR_SHAPE_DEVICE_V1_DESTROY, 1)));
            let rp = std::mem::replace(&mut proxies.relative_pointer, ptr::null_mut());
            inner.destroy_proxy(rp, Some((ZWP_RELATIVE_POINTER_V1_DESTROY, 1)));
            let ptr_proxy = std::mem::replace(&mut proxies.pointer, ptr::null_mut());
            inner.destroy_proxy(
                ptr_proxy,
                Some((WL_POINTER_RELEASE, WL_POINTER_RELEASE_SINCE_VERSION)),
            );
            let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.has_relative_pointer = false;
            st.on_pointer_leave();
        }
    }
    0
}

unsafe extern "C" fn dispatch_keyboard(
    user_data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    let inner = unsafe { inner_from_data(user_data) };
    match opcode {
        // keymap(format: u, fd: h, size: u) — we map physical evdev codes directly,
        // so close the compositor's keymap fd immediately to avoid leaking descriptors.
        0 => {
            let fd = unsafe { (*args.add(1)).h };
            if fd >= 0 {
                unsafe { libc::close(fd) };
            }
        }
        1 => {
            let surface = unsafe { (*args.add(1)).o };
            let keys_arr = unsafe { (*args.add(2)).a };
            let our_surface = inner
                .proxies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .surface;
            if surface == our_surface && !our_surface.is_null() {
                let mut keys = Vec::new();
                if !keys_arr.is_null() {
                    let arr = unsafe { &*keys_arr };
                    if !arr.data.is_null() && arr.size >= size_of::<u32>() {
                        let count = arr.size / size_of::<u32>();
                        // SAFETY: Wayland guarantees `wl_keyboard.enter`'s `keys`
                        // array holds `uint32_t` evdev keycodes.
                        let slice =
                            unsafe { std::slice::from_raw_parts(arr.data.cast::<u32>(), count) };
                        keys.extend_from_slice(slice);
                    }
                }
                let awake = {
                    let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.on_keyboard_enter(&keys);
                    state.display_awake()
                };
                if awake {
                    // SAFETY: runs on the event thread owning the proxies.
                    unsafe { inner.apply_idle_inhibit(true) };
                }
            }
        }
        2 => {
            let awake = {
                let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                state.on_keyboard_leave();
                state.display_awake()
            };
            // SAFETY: runs on the event thread owning the proxies.
            unsafe { inner.apply_idle_inhibit(awake) };
        }
        3 => {
            let (key, state) = unsafe { ((*args.add(2)).u, (*args.add(3)).u) };
            inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_keyboard_key(key, state);
        }
        _ => {}
    }
    0
}

unsafe extern "C" fn dispatch_pointer(
    user_data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    let inner = unsafe { inner_from_data(user_data) };
    match opcode {
        0 => {
            let (serial, surface, sx, sy) = unsafe {
                (
                    (*args).u,
                    (*args.add(1)).o,
                    (*args.add(2)).f,
                    (*args.add(3)).f,
                )
            };
            let our_surface = inner
                .proxies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .surface;
            if surface == our_surface && !our_surface.is_null() {
                let hidden = {
                    let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.on_pointer_enter(serial, sx, sy);
                    st.cursor_hidden
                };
                if hidden {
                    unsafe { inner.apply_cursor_visibility(true) };
                }
            }
        }
        1 => {
            inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_pointer_leave();
        }
        2 => {
            let (sx, sy) = unsafe { ((*args.add(1)).f, (*args.add(2)).f) };
            inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_pointer_motion(sx, sy);
        }
        3 => {
            let (button, state) = unsafe { ((*args.add(2)).u, (*args.add(3)).u) };
            inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_pointer_button(button, state);
        }
        4 => {
            let (axis, value) = unsafe { ((*args.add(1)).u, (*args.add(2)).f) };
            inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_pointer_axis(axis, value);
        }
        5 => {
            inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_pointer_frame();
        }
        8 => {
            let (axis, discrete) = unsafe { ((*args).u, (*args.add(1)).i) };
            inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_pointer_axis_discrete(axis, discrete);
        }
        _ => {}
    }
    0
}

unsafe extern "C" fn dispatch_relative_pointer(
    user_data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != 0 {
        return 0;
    }
    let inner = unsafe { inner_from_data(user_data) };
    let (dx_unaccel, dy_unaccel) = unsafe { ((*args.add(4)).f, (*args.add(5)).f) };
    inner
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .on_relative_motion(dx_unaccel, dy_unaccel);
    0
}

unsafe extern "C" fn dispatch_confined_pointer(
    _user_data: *const c_void,
    _target: *mut c_void,
    _opcode: u32,
    _msg: *const WlMessage,
    _args: *mut WlArgument,
) -> c_int {
    0
}

unsafe extern "C" fn dispatch_locked_pointer(
    _user_data: *const c_void,
    _target: *mut c_void,
    _opcode: u32,
    _msg: *const WlMessage,
    _args: *mut WlArgument,
) -> c_int {
    // `locked` (0) and `unlocked` (1) notifications; persistent locks reactivate
    // automatically when focus returns.
    0
}


pub struct Display {
    wl: &'static Wayland,
    display: *mut WlDisplay,
    display_wrapper: *mut c_void,
    queue: *mut WlEventQueue,
    inner: Box<Inner>,
}

// SAFETY: `Display` synchronizes shared state through `Mutex`/`Atomic*`, and
// Wayland proxy operations after `wait_event` starts are funneled onto the
// event thread via `pending_ops` + `wake_fd`.
unsafe impl Send for Display {}
// SAFETY: as above.
unsafe impl Sync for Display {}

impl Display {
    pub fn open() -> Result<Self, String> {
        let wl = wayland()?;
        // SAFETY: `NULL` uses `$WAYLAND_SOCKET` / `$WAYLAND_DISPLAY`.
        let display = unsafe { (wl.display_connect)(ptr::null()) };
        if display.is_null() {
            return Err(format!(
                "cannot connect to the Wayland compositor ({:?})",
                std::env::var_os("WAYLAND_DISPLAY")
            ));
        }

        let wake_fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if wake_fd < 0 {
            unsafe { (wl.display_disconnect)(display) };
            return Err("failed to create Wayland wake eventfd".into());
        }

        let queue = unsafe { (wl.display_create_queue)(display) };
        if queue.is_null() {
            unsafe {
                libc::close(wake_fd);
                (wl.display_disconnect)(display);
            }
            return Err("wl_display_create_queue failed".into());
        }

        let display_wrapper = unsafe { (wl.proxy_create_wrapper)(display) };
        if display_wrapper.is_null() {
            unsafe {
                (wl.event_queue_destroy)(queue);
                libc::close(wake_fd);
                (wl.display_disconnect)(display);
            }
            return Err("wl_proxy_create_wrapper failed".into());
        }
        unsafe { (wl.proxy_set_queue)(display_wrapper, queue) };

        let d = Self {
            wl,
            display,
            display_wrapper,
            queue,
            inner: Box::new(Inner {
                wl,
                proxies: Mutex::new(Proxies::new()),
                state: Mutex::new(WindowState::new()),
                configured_cv: Condvar::new(),
                client_size_packed: AtomicU64::new(0),
                pending_ops: Mutex::new(VecDeque::new()),
                event_loop_running: AtomicBool::new(false),
                wake_fd,
            }),
        };

        d.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .wanted_output = crate::window::fullscreen_output();
        let inner_ptr = ptr::from_ref(&*d.inner).cast::<c_void>();
        // SAFETY: `display_wrapper` is live and attached to `queue`; `inner` is
        // heap-pinned and outlives all proxies (see `Drop`).
        unsafe {
            let mut args = [WlArgument { o: ptr::null_mut() }];
            let ver = (wl.proxy_get_version)(d.display_wrapper);
            let registry = (wl.proxy_marshal_array_flags)(
                d.display_wrapper,
                WL_DISPLAY_GET_REGISTRY,
                wl.wl_registry_interface,
                ver,
                0,
                args.as_mut_ptr(),
            );
            if registry.is_null() {
                return Err("wl_display_get_registry failed".into());
            }
            (wl.proxy_add_dispatcher)(registry, dispatch_registry, inner_ptr, inner_ptr.cast_mut());
            d.inner
                .proxies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .registry = registry;

            if (wl.display_roundtrip_queue)(d.display, d.queue) < 0 {
                return Err("Wayland initial roundtrip failed".into());
            }
            if (wl.display_roundtrip_queue)(d.display, d.queue) < 0 {
                return Err("Wayland globals roundtrip failed".into());
            }
        }

        let (has_compositor, has_xdg) = {
            let p = d.inner.proxies.lock().unwrap_or_else(|e| e.into_inner());
            (!p.compositor.is_null(), !p.xdg_wm_base.is_null())
        };
        if !has_compositor {
            return Err("Wayland compositor did not advertise wl_compositor".into());
        }
        if !has_xdg {
            return Err("Wayland compositor did not advertise xdg_wm_base".into());
        }
        {
            let state = d.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let (outputs, fullscreen_on) = state.describe_outputs();
            if state.wanted_output.is_some() && state.named_output().is_none() {
                tracing::warn!(outputs, fullscreen_on, "native Wayland outputs");
            } else {
                tracing::info!(outputs, fullscreen_on, "native Wayland outputs");
            }
        }

        Ok(d)
    }

    pub fn raw_display(&self) -> *mut c_void {
        self.display
    }

    pub fn screen_size(&self) -> (u16, u16) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .screen_size()
    }

    /// Runs `f` on a bare `wl_surface *` of this connection: no role, never committed, so the
    /// compositor shows nothing; destroyed when `f` returns. A Vulkan surface made on it asks
    /// what any surface here would offer, before the title's window exists.
    pub fn with_bare_surface<R>(&self, f: impl FnOnce(*mut c_void) -> R) -> Result<R, String> {
        let wl = self.wl;
        let compositor = self
            .inner
            .proxies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .compositor;
        // SAFETY: `compositor` is verified non-null in `open()` and lives as long as `self`.
        let surface = unsafe {
            let mut a = [WlArgument { o: ptr::null_mut() }];
            (wl.proxy_marshal_array_flags)(
                compositor,
                WL_COMPOSITOR_CREATE_SURFACE,
                wl.wl_surface_interface,
                (wl.proxy_get_version)(compositor),
                0,
                a.as_mut_ptr(),
            )
        };
        if surface.is_null() {
            return Err("wl_compositor_create_surface failed".into());
        }
        let result = f(surface.cast());
        // SAFETY: `surface` was made above and nothing else holds it once `f` has returned.
        unsafe {
            self.inner
                .destroy_proxy(surface, Some((WL_SURFACE_DESTROY, 1)))
        };
        Ok(result)
    }

    pub fn create_window(
        &self,
        width: u16,
        height: u16,
        name: &str,
        fullscreen: bool,
    ) -> Result<*mut c_void, String> {
        let wl = self.wl;
        let inner_ptr = ptr::from_ref(&*self.inner).cast::<c_void>();
        let mut proxies = self.inner.proxies.lock().unwrap_or_else(|e| e.into_inner());
        if !proxies.surface.is_null() {
            return Err("Wayland window already created".into());
        }

        // SAFETY: `compositor` and `xdg_wm_base` are verified non-null in `open()`.
        unsafe {
            let mut a = [WlArgument { o: ptr::null_mut() }];
            let surface = (wl.proxy_marshal_array_flags)(
                proxies.compositor,
                WL_COMPOSITOR_CREATE_SURFACE,
                wl.wl_surface_interface,
                (wl.proxy_get_version)(proxies.compositor),
                0,
                a.as_mut_ptr(),
            );
            if surface.is_null() {
                return Err("wl_compositor_create_surface failed".into());
            }
            (wl.proxy_add_dispatcher)(surface, dispatch_surface, inner_ptr, inner_ptr.cast_mut());

            let mut xdg_args = [WlArgument { o: ptr::null_mut() }, WlArgument { o: surface }];
            let xdg_surface = (wl.proxy_marshal_array_flags)(
                proxies.xdg_wm_base,
                XDG_WM_BASE_GET_XDG_SURFACE,
                wl.protocols.xdg_surface,
                (wl.proxy_get_version)(proxies.xdg_wm_base),
                0,
                xdg_args.as_mut_ptr(),
            );
            if xdg_surface.is_null() {
                self.inner
                    .destroy_proxy(surface, Some((WL_SURFACE_DESTROY, 1)));
                return Err("xdg_wm_base_get_xdg_surface failed".into());
            }
            (wl.proxy_add_dispatcher)(
                xdg_surface,
                dispatch_xdg_surface,
                inner_ptr,
                inner_ptr.cast_mut(),
            );

            let mut tl_args = [WlArgument { o: ptr::null_mut() }];
            let xdg_toplevel = (wl.proxy_marshal_array_flags)(
                xdg_surface,
                XDG_SURFACE_GET_TOPLEVEL,
                wl.protocols.xdg_toplevel,
                (wl.proxy_get_version)(xdg_surface),
                0,
                tl_args.as_mut_ptr(),
            );
            if xdg_toplevel.is_null() {
                self.inner
                    .destroy_proxy(xdg_surface, Some((XDG_SURFACE_DESTROY, 1)));
                self.inner
                    .destroy_proxy(surface, Some((WL_SURFACE_DESTROY, 1)));
                return Err("xdg_surface_get_toplevel failed".into());
            }
            (wl.proxy_add_dispatcher)(
                xdg_toplevel,
                dispatch_xdg_toplevel,
                inner_ptr,
                inner_ptr.cast_mut(),
            );

            let tl_ver = (wl.proxy_get_version)(xdg_toplevel);
            let title = CString::new(name).unwrap_or_else(|_| c"PengVIn".to_owned());
            let mut title_args = [WlArgument { s: title.as_ptr() }];
            (wl.proxy_marshal_array_flags)(
                xdg_toplevel,
                XDG_TOPLEVEL_SET_TITLE,
                ptr::null(),
                tl_ver,
                0,
                title_args.as_mut_ptr(),
            );

            let mut app_id_args = [WlArgument {
                s: c"pengvin".as_ptr(),
            }];
            (wl.proxy_marshal_array_flags)(
                xdg_toplevel,
                XDG_TOPLEVEL_SET_APP_ID,
                ptr::null(),
                tl_ver,
                0,
                app_id_args.as_mut_ptr(),
            );

            if !proxies.decoration_manager.is_null() {
                let mut dec_args = [
                    WlArgument { o: ptr::null_mut() },
                    WlArgument { o: xdg_toplevel },
                ];
                let dec = (wl.proxy_marshal_array_flags)(
                    proxies.decoration_manager,
                    ZXDG_DECORATION_MANAGER_V1_GET_TOPLEVEL_DECORATION,
                    wl.protocols.toplevel_decoration,
                    (wl.proxy_get_version)(proxies.decoration_manager),
                    0,
                    dec_args.as_mut_ptr(),
                );
                if !dec.is_null() {
                    let mut mode_args = [WlArgument {
                        u: ZXDG_TOPLEVEL_DECORATION_V1_MODE_SERVER_SIDE,
                    }];
                    (wl.proxy_marshal_array_flags)(
                        dec,
                        ZXDG_TOPLEVEL_DECORATION_V1_SET_MODE,
                        ptr::null(),
                        (wl.proxy_get_version)(dec),
                        0,
                        mode_args.as_mut_ptr(),
                    );
                    proxies.decoration = dec;
                }
            }

            if !proxies.viewporter.is_null() {
                let mut vp_args = [WlArgument { o: ptr::null_mut() }, WlArgument { o: surface }];
                proxies.viewport = (wl.proxy_marshal_array_flags)(
                    proxies.viewporter,
                    WP_VIEWPORTER_GET_VIEWPORT,
                    wl.protocols.viewport,
                    (wl.proxy_get_version)(proxies.viewporter),
                    0,
                    vp_args.as_mut_ptr(),
                );
            }
            if !proxies.viewport.is_null() && !proxies.fractional_scale_manager.is_null() {
                let mut fs_args = [WlArgument { o: ptr::null_mut() }, WlArgument { o: surface }];
                let p = (wl.proxy_marshal_array_flags)(
                    proxies.fractional_scale_manager,
                    WP_FRACTIONAL_SCALE_MANAGER_V1_GET_FRACTIONAL_SCALE,
                    wl.protocols.fractional_scale,
                    (wl.proxy_get_version)(proxies.fractional_scale_manager),
                    0,
                    fs_args.as_mut_ptr(),
                );
                if !p.is_null() {
                    (wl.proxy_add_dispatcher)(
                        p,
                        dispatch_fractional_scale,
                        inner_ptr,
                        inner_ptr.cast_mut(),
                    );
                    proxies.fractional_scale = p;
                }
            }

            if !proxies.content_type_manager.is_null() {
                let mut ct_args = [WlArgument { o: ptr::null_mut() }, WlArgument { o: surface }];
                let ct = (wl.proxy_marshal_array_flags)(
                    proxies.content_type_manager,
                    WP_CONTENT_TYPE_MANAGER_V1_GET_SURFACE_CONTENT_TYPE,
                    wl.protocols.content_type,
                    (wl.proxy_get_version)(proxies.content_type_manager),
                    0,
                    ct_args.as_mut_ptr(),
                );
                if !ct.is_null() {
                    let mut type_args = [WlArgument {
                        u: WP_CONTENT_TYPE_V1_TYPE_GAME,
                    }];
                    (wl.proxy_marshal_array_flags)(
                        ct,
                        WP_CONTENT_TYPE_V1_SET_CONTENT_TYPE,
                        ptr::null(),
                        (wl.proxy_get_version)(ct),
                        0,
                        type_args.as_mut_ptr(),
                    );
                    proxies.content_type = ct;
                    tracing::info!(
                        "native Wayland window: content type set to game (wp_content_type_v1)"
                    );
                }
            }

            if fullscreen {
                let mut fs_args = [WlArgument {
                    o: self.inner.fullscreen_output(),
                }];
                (wl.proxy_marshal_array_flags)(
                    xdg_toplevel,
                    XDG_TOPLEVEL_SET_FULLSCREEN,
                    ptr::null(),
                    tl_ver,
                    0,
                    fs_args.as_mut_ptr(),
                );
            }

            proxies.surface = surface;
            proxies.xdg_surface = xdg_surface;
            proxies.xdg_toplevel = xdg_toplevel;
            {
                let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                state.set_initial_size(width, height);
                state.fullscreen = fullscreen;
                state.has_viewport = !proxies.viewport.is_null();
            }
            self.inner
                .store_client_size(u32::from(width.max(1)), u32::from(height.max(1)));
            (wl.display_flush)(self.display);
            Ok(surface)
        }
    }

    pub fn map(&self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        if self.inner.event_loop_running.load(Ordering::Acquire) {
            self.inner
                .pending_ops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(PendingOp::Map);
            self.inner.wake();

            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            while !state.configured {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let (s, wait) = self
                    .inner
                    .configured_cv
                    .wait_timeout(state, rem)
                    .unwrap_or_else(|e| e.into_inner());
                state = s;
                if wait.timed_out() {
                    break;
                }
            }
            return;
        }

        unsafe {
            self.inner.commit_surface();
            (self.wl.display_flush)(self.display);
        }
        let wl_fd = unsafe { (self.wl.display_get_fd)(self.display) };
        while !self
            .inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .configured
        {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            unsafe {
                while (self.wl.display_prepare_read_queue)(self.display, self.queue) != 0 {
                    if (self.wl.display_dispatch_queue_pending)(self.display, self.queue) < 0 {
                        return;
                    }
                    if self
                        .inner
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .configured
                    {
                        let _ = (self.wl.display_flush)(self.display);
                        return;
                    }
                }
                if (self.wl.display_flush)(self.display) < 0 {
                    let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    if err != libc::EAGAIN {
                        (self.wl.display_cancel_read)(self.display);
                        return;
                    }
                }
                let mut pfd = libc::pollfd {
                    fd: wl_fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                let timeout_ms = rem.as_millis().min(i32::MAX as u128) as c_int;
                let rc = libc::poll(&raw mut pfd, 1, timeout_ms);
                if rc > 0 && pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                    if (self.wl.display_read_events)(self.display) < 0 {
                        return;
                    }
                    if (self.wl.display_dispatch_queue_pending)(self.display, self.queue) < 0 {
                        return;
                    }
                } else {
                    (self.wl.display_cancel_read)(self.display);
                    if rc == 0 {
                        break;
                    }
                }
            }
        }
        unsafe { (self.wl.display_flush)(self.display) };
    }

    pub fn request_close(&self) {
        self.inner
            .pending_ops
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(PendingOp::RequestClose);
        self.inner.wake();
    }

    pub fn size_line(&self) -> String {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .size_line()
    }

    pub fn client_size(&self) -> Option<(u32, u32)> {
        let packed = self.inner.client_size_packed.load(Ordering::Acquire);
        let w = (packed >> 32) as u32;
        let h = packed as u32;
        (w > 0 && h > 0).then_some((w, h))
    }

    pub fn focused(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keyboard_focus
    }

    pub fn keys_down(&self) -> Vec<u8> {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.keyboard_focus {
            return Vec::new();
        }
        crate::keys::held_evdev(state.keys_down.iter().copied())
    }

    pub fn pointer(&self) -> Option<Pointer> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pointer_snapshot()
    }

    pub fn take_wheel(&self) -> i32 {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_wheel()
    }

    pub fn hide_cursor(&self, hidden: bool) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cursor_hidden = hidden;
        if self.inner.event_loop_running.load(Ordering::Acquire) {
            self.inner
                .pending_ops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(PendingOp::HideCursor(hidden));
            self.inner.wake();
        } else {
            unsafe {
                self.inner.apply_cursor_visibility(hidden);
                (self.wl.display_flush)(self.display);
            }
        }
    }

    /// `apply_cursor_hint`: it takes effect at the next present).
    pub fn set_cursor_position_hint(&self, x: f64, y: f64) {
        let (x, y) = ((x * 256.0) as i32, (y * 256.0) as i32);
        if self.inner.event_loop_running.load(Ordering::Acquire) {
            self.inner
                .pending_ops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(PendingOp::CursorHint(x, y));
            self.inner.wake();
        } else {
            unsafe {
                self.inner.apply_cursor_hint(x, y);
                (self.wl.display_flush)(self.display);
            }
        }
    }

    pub fn set_pointer_confined(&self, confined: bool) {
        if confined {
            self.inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_pointer_locked(false);
        }
        if self.inner.event_loop_running.load(Ordering::Acquire) {
            self.inner
                .pending_ops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(PendingOp::SetPointerConfined(confined));
            self.inner.wake();
        } else {
            unsafe {
                self.inner.apply_pointer_confine(confined);
                (self.wl.display_flush)(self.display);
            }
        }
    }

    pub fn set_pointer_locked(&self, locked: bool) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_pointer_locked(locked);
        if self.inner.event_loop_running.load(Ordering::Acquire) {
            self.inner
                .pending_ops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(PendingOp::SetPointerLocked(locked));
            self.inner.wake();
        } else {
            unsafe {
                self.inner.apply_pointer_lock(locked);
                (self.wl.display_flush)(self.display);
            }
        }
    }

    pub fn set_fullscreen(&self, fullscreen: bool) {
        if self.inner.event_loop_running.load(Ordering::Acquire) {
            self.inner
                .pending_ops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(PendingOp::SetFullscreen(fullscreen));
            self.inner.wake();
        } else {
            unsafe {
                self.inner.apply_fullscreen(fullscreen);
                (self.wl.display_flush)(self.display);
            }
        }
    }

    pub fn take_pointer_delta(&self) -> (i32, i32) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_pointer_delta()
    }

    pub fn wait_event(&self) -> Option<Event> {
        self.inner.event_loop_running.store(true, Ordering::Release);
        let wl = self.wl;
        let wl_fd = unsafe { (wl.display_get_fd)(self.display) };
        let wake_fd = self.inner.wake_fd;

        let pop = || {
            self.inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .events
                .pop_front()
        };

        loop {
            self.inner.process_pending_ops();
            if let Some(ev) = pop() {
                return Some(ev);
            }

            // SAFETY: canonical libwayland-client thread-safe read sequence on
            // our private `wl_event_queue`. Every `prepare_read_queue == 0` is
            // paired with either `read_events` or `cancel_read`.
            unsafe {
                if (wl.display_get_error)(self.display) != 0 {
                    return None;
                }
                while (wl.display_prepare_read_queue)(self.display, self.queue) != 0 {
                    if (wl.display_dispatch_queue_pending)(self.display, self.queue) < 0 {
                        return None;
                    }
                    self.inner.process_pending_ops();
                    if let Some(ev) = pop() {
                        return Some(ev);
                    }
                }

                let mut need_pollout = false;
                if (wl.display_flush)(self.display) < 0 {
                    let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    if err == libc::EAGAIN {
                        need_pollout = true;
                    } else {
                        (wl.display_cancel_read)(self.display);
                        return None;
                    }
                }

                let mut fds = [
                    libc::pollfd {
                        fd: wl_fd,
                        events: libc::POLLIN | if need_pollout { libc::POLLOUT } else { 0 },
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let rc = libc::poll(fds.as_mut_ptr(), 2, -1);
                if rc < 0 {
                    let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    (wl.display_cancel_read)(self.display);
                    if err == libc::EINTR {
                        continue;
                    }
                    return None;
                }

                if fds[1].revents & libc::POLLIN != 0 {
                    let mut counter = 0u64;
                    let _ = libc::read(wake_fd, (&raw mut counter).cast(), size_of::<u64>());
                }

                if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                    if (wl.display_read_events)(self.display) < 0 {
                        return None;
                    }
                    if (wl.display_dispatch_queue_pending)(self.display, self.queue) < 0 {
                        return None;
                    }
                    if let Some(ev) = pop() {
                        return Some(ev);
                    }
                } else {
                    (wl.display_cancel_read)(self.display);
                }
            }
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        // Destroy all proxies, wrapper, queue, and display BEFORE `self.inner`
        // drops so no dispatcher callback can fire after `Inner` is freed.
        let mut p = self.inner.proxies.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            self.inner
                .destroy_proxy(p.idle_inhibitor, Some((ZWP_IDLE_INHIBITOR_V1_DESTROY, 1)));
            self.inner.destroy_proxy(
                p.idle_inhibit_manager,
                Some((ZWP_IDLE_INHIBIT_MANAGER_V1_DESTROY, 1)),
            );
            self.inner
                .destroy_proxy(p.locked_pointer, Some((ZWP_LOCKED_POINTER_V1_DESTROY, 1)));
            self.inner.destroy_proxy(
                p.confined_pointer,
                Some((ZWP_CONFINED_POINTER_V1_DESTROY, 1)),
            );
            self.inner.destroy_proxy(
                p.cursor_shape_device,
                Some((WP_CURSOR_SHAPE_DEVICE_V1_DESTROY, 1)),
            );
            self.inner.destroy_proxy(
                p.relative_pointer,
                Some((ZWP_RELATIVE_POINTER_V1_DESTROY, 1)),
            );
            self.inner.destroy_proxy(
                p.keyboard,
                Some((WL_KEYBOARD_RELEASE, WL_KEYBOARD_RELEASE_SINCE_VERSION)),
            );
            self.inner.destroy_proxy(
                p.pointer,
                Some((WL_POINTER_RELEASE, WL_POINTER_RELEASE_SINCE_VERSION)),
            );
            self.inner.destroy_proxy(
                p.content_type,
                Some((WP_CONTENT_TYPE_V1_DESTROY, 1)),
            );
            self.inner.destroy_proxy(
                p.fractional_scale,
                Some((WP_FRACTIONAL_SCALE_V1_DESTROY, 1)),
            );
            self.inner
                .destroy_proxy(p.viewport, Some((WP_VIEWPORT_DESTROY, 1)));
            self.inner
                .destroy_proxy(p.decoration, Some((ZXDG_TOPLEVEL_DECORATION_V1_DESTROY, 1)));
            self.inner
                .destroy_proxy(p.xdg_toplevel, Some((XDG_TOPLEVEL_DESTROY, 1)));
            self.inner
                .destroy_proxy(p.xdg_surface, Some((XDG_SURFACE_DESTROY, 1)));
            self.inner
                .destroy_proxy(p.surface, Some((WL_SURFACE_DESTROY, 1)));
            for out in p.outputs.drain(..) {
                self.inner.destroy_proxy(
                    out,
                    Some((WL_OUTPUT_RELEASE, WL_OUTPUT_RELEASE_SINCE_VERSION)),
                );
            }
            self.inner.destroy_proxy(
                p.seat,
                Some((WL_SEAT_RELEASE, WL_SEAT_RELEASE_SINCE_VERSION)),
            );
            self.inner
                .destroy_proxy(p.viewporter, Some((WP_VIEWPORTER_DESTROY, 1)));
            self.inner.destroy_proxy(
                p.fractional_scale_manager,
                Some((WP_FRACTIONAL_SCALE_MANAGER_V1_DESTROY, 1)),
            );
            self.inner.destroy_proxy(
                p.content_type_manager,
                Some((WP_CONTENT_TYPE_MANAGER_V1_DESTROY, 1)),
            );
            self.inner.destroy_proxy(
                p.cursor_shape_manager,
                Some((WP_CURSOR_SHAPE_MANAGER_V1_DESTROY, 1)),
            );
            self.inner.destroy_proxy(
                p.pointer_constraints,
                Some((ZWP_POINTER_CONSTRAINTS_V1_DESTROY, 1)),
            );
            self.inner.destroy_proxy(
                p.relative_pointer_manager,
                Some((ZWP_RELATIVE_POINTER_MANAGER_V1_DESTROY, 1)),
            );
            self.inner.destroy_proxy(
                p.decoration_manager,
                Some((ZXDG_DECORATION_MANAGER_V1_DESTROY, 1)),
            );
            self.inner
                .destroy_proxy(p.xdg_wm_base, Some((XDG_WM_BASE_DESTROY, 1)));
            self.inner.destroy_proxy(p.compositor, None);
            self.inner.destroy_proxy(p.registry, None);
            drop(p);

            (self.wl.proxy_wrapper_destroy)(self.display_wrapper);
            (self.wl.event_queue_destroy)(self.queue);
            (self.wl.display_disconnect)(self.display);
            libc::close(self.inner.wake_fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_wayland_util() {
        assert_eq!(size_of::<WlMessage>(), 24);
        assert_eq!(size_of::<WlInterface>(), 40);
        assert_eq!(size_of::<WlArray>(), 24);
        assert_eq!(size_of::<WlArgument>(), 8);
    }

    /// The idle-inhibit tables are `idle-inhibit-unstable-v1` as
    /// `wayland-scanner` prints them: the manager's `create_inhibitor`
    /// (opcode 1) takes the new inhibitor and the title's surface, the inhibitor only
    /// destroys, and neither has events.
    #[test]
    fn idle_inhibit_tables_match_the_protocol() {
        let surface = alloc_interface();
        let protocols = build_protocols(
            surface.cast_const(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
        );
        // SAFETY: `build_protocols` hands back the tables it allocated, live
        // for the process, and they reference the surface interface passed in.
        unsafe {
            let manager = &*protocols.idle_inhibit_manager;
            assert_eq!(
                CStr::from_ptr(manager.name).to_bytes(),
                b"zwp_idle_inhibit_manager_v1"
            );
            assert_eq!(
                (manager.version, manager.method_count, manager.event_count),
                (1, 2, 0)
            );
            let destroy = &*manager.methods;
            assert_eq!(CStr::from_ptr(destroy.name).to_bytes(), b"destroy");
            let create = &*manager.methods.add(1);
            assert_eq!(CStr::from_ptr(create.name).to_bytes(), b"create_inhibitor");
            assert_eq!(CStr::from_ptr(create.signature).to_bytes(), b"no");
            let types = std::slice::from_raw_parts(create.types, 2);
            assert_eq!((*types[0]).name, (*protocols.idle_inhibitor).name);
            assert_eq!(types[1], surface.cast_const());

            let inhibitor = &*protocols.idle_inhibitor;
            assert_eq!(
                CStr::from_ptr(inhibitor.name).to_bytes(),
                b"zwp_idle_inhibitor_v1"
            );
            assert_eq!(
                (
                    inhibitor.version,
                    inhibitor.method_count,
                    inhibitor.event_count
                ),
                (1, 1, 0)
            );
            assert_eq!(
                CStr::from_ptr((*inhibitor.methods).name).to_bytes(),
                b"destroy"
            );
        }
    }

    /// The content-type tables are `content-type-v1` as `wayland-scanner`
    /// prints them: the manager's `get_surface_content_type` (opcode 1) takes
    /// the new `wp_content_type_v1` and the title's surface, the content-type
    /// proxy exposes `destroy` (0) and `set_content_type(u)` (1) with `game` = 3,
    /// and neither has events.
    #[test]
    fn content_type_tables_match_the_protocol() {
        let surface = alloc_interface();
        let protocols = build_protocols(
            surface.cast_const(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
        );
        // SAFETY: `build_protocols` hands back the tables it allocated, live
        // for the process, and they reference the surface interface passed in.
        unsafe {
            let manager = &*protocols.content_type_manager;
            assert_eq!(
                CStr::from_ptr(manager.name).to_bytes(),
                b"wp_content_type_manager_v1"
            );
            assert_eq!(
                (manager.version, manager.method_count, manager.event_count),
                (1, 2, 0)
            );
            let destroy = &*manager.methods;
            assert_eq!(CStr::from_ptr(destroy.name).to_bytes(), b"destroy");
            assert_eq!(CStr::from_ptr(destroy.signature).to_bytes(), b"");
            let get = &*manager.methods.add(1);
            assert_eq!(
                CStr::from_ptr(get.name).to_bytes(),
                b"get_surface_content_type"
            );
            assert_eq!(CStr::from_ptr(get.signature).to_bytes(), b"no");
            let types = std::slice::from_raw_parts(get.types, 2);
            assert_eq!((*types[0]).name, (*protocols.content_type).name);
            assert_eq!(types[1], surface.cast_const());

            let content_type = &*protocols.content_type;
            assert_eq!(
                CStr::from_ptr(content_type.name).to_bytes(),
                b"wp_content_type_v1"
            );
            assert_eq!(
                (
                    content_type.version,
                    content_type.method_count,
                    content_type.event_count
                ),
                (1, 2, 0)
            );
            let ct_destroy = &*content_type.methods;
            assert_eq!(CStr::from_ptr(ct_destroy.name).to_bytes(), b"destroy");
            assert_eq!(CStr::from_ptr(ct_destroy.signature).to_bytes(), b"");
            let set = &*content_type.methods.add(1);
            assert_eq!(CStr::from_ptr(set.name).to_bytes(), b"set_content_type");
            assert_eq!(CStr::from_ptr(set.signature).to_bytes(), b"u");
            assert_eq!(WP_CONTENT_TYPE_V1_TYPE_GAME, 3);
        }
    }
}
