#![allow(non_snake_case)]

use std::ffi::{CStr, OsStr, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::sync::OnceLock;
use pengvin_probe::Mutex;

use crate::wayland;
use crate::x11::{self, Pointer};

#[repr(C)]
pub struct WNDCLASSEXA {
    pub cbSize: u32,
    pub style: u32,
    pub lpfnWndProc: usize,
    pub cbClsExtra: i32,
    pub cbWndExtra: i32,
    pub hInstance: usize,
    pub hIcon: usize,
    pub hCursor: usize,
    pub hbrBackground: usize,
    pub lpszMenuName: *const c_char,
    pub lpszClassName: *const c_char,
    pub hIconSm: usize,
}

const WM_NCCREATE: u32 = 0x0081;

struct Class {
    name: String,
    atom: u16,
    procedure: usize,
}

static CLASSES: Mutex<Vec<Class>> = Mutex::new(Vec::new());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeWindow {
    Wayland {
        display: *mut c_void,
        surface: *mut c_void,
    },
    X11 {
        connection: *mut c_void,
        window: u32,
    },
}

#[derive(Clone, Copy)]
enum WindowHandle {
    Wayland(usize),
    X11(u32),
}

#[derive(Clone, Copy)]
struct Window {
    hwnd: usize,
    handle: WindowHandle,
    thread: u32,
}

static WINDOW: Mutex<Option<Window>> = Mutex::new(None);
static SHOWN: AtomicBool = AtomicBool::new(false);
static FULLSCREEN: Mutex<FullscreenMode> = Mutex::new(FullscreenMode { boot: None, now: None });

/// The mode the window opened in and the one last sent to the compositor; None before the window opens.
struct FullscreenMode {
    boot: Option<bool>,
    now: Option<bool>,
}

#[derive(Clone, Copy)]
enum ModeChange {
    Open(bool),
    Set(bool),
    Toggle,
}

/// Records the new mode and sends it in one step, so the last request sent is always the one recorded.
fn change_mode(mode: &Mutex<FullscreenMode>, change: ModeChange, send: impl FnOnce(bool)) -> Option<bool> {
    let mut mode = mode.lock().unwrap_or_else(|e| e.into_inner());
    let fullscreen = match change {
        ModeChange::Open(fullscreen) => {
            mode.boot = Some(fullscreen);
            fullscreen
        }
        ModeChange::Set(fullscreen) => fullscreen,
        ModeChange::Toggle => !mode.now?,
    };
    mode.now = Some(fullscreen);
    send(fullscreen);
    Some(fullscreen)
}

pub fn fullscreen() -> Option<bool> {
    FULLSCREEN.lock().unwrap_or_else(|e| e.into_inner()).now
}

/// Whether the window left the mode it opened in, by the menu or by Alt+Enter.
pub fn fullscreen_changed() -> bool {
    FULLSCREEN.lock().unwrap_or_else(|e| e.into_inner()).changed()
}

impl FullscreenMode {
    fn changed(&self) -> bool {
        self.boot.zip(self.now).is_some_and(|(boot, now)| boot != now)
    }
}

/// X11: the back and forward buttons held (bits 0 and 1) and the wheel's notches not yet taken
/// (+ up), from the window's button events; the server's pointer query has neither.
static X11_SIDE: AtomicU8 = AtomicU8::new(0);
static X11_WHEEL: AtomicI32 = AtomicI32::new(0);

fn x11_button(button: u8, pressed: bool) {
    match (button, pressed) {
        (4, true) => {
            X11_WHEEL.fetch_add(1, Ordering::Relaxed);
        }
        (5, true) => {
            X11_WHEEL.fetch_sub(1, Ordering::Relaxed);
        }
        (8 | 9, _) => {
            let bit = 1 << (button - 8);
            if pressed {
                X11_SIDE.fetch_or(bit, Ordering::Relaxed);
            } else {
                X11_SIDE.fetch_and(!bit, Ordering::Relaxed);
            }
        }
        _ => {}
    }
}

enum DisplayServer {
    Wayland(wayland::Display),
    X11(x11::Display),
}

fn prefer_wayland(wayland_display: Option<&OsStr>, wayland_socket: Option<&OsStr>) -> bool {
    wayland_display.is_some_and(|v| !v.is_empty()) || wayland_socket.is_some_and(|v| !v.is_empty())
}

impl DisplayServer {
    fn open() -> Result<Self, String> {
        let wl_display = std::env::var_os("WAYLAND_DISPLAY");
        let wl_socket = std::env::var_os("WAYLAND_SOCKET");
        if prefer_wayland(wl_display.as_deref(), wl_socket.as_deref()) {
            match wayland::Display::open() {
                Ok(d) => return Ok(Self::Wayland(d)),
                Err(wl_err) => {
                    tracing::warn!(error = %wl_err, "Wayland unavailable; falling back to X11");
                    return x11::Display::open()
                        .map(Self::X11)
                        .map_err(|x11_err| format!("Wayland: {wl_err}; X11 fallback: {x11_err}"));
                }
            }
        }
        x11::Display::open().map(Self::X11)
    }

    fn screen_size(&self) -> (u16, u16) {
        match self {
            Self::Wayland(d) => d.screen_size(),
            Self::X11(d) => d.screen_size(),
        }
    }

    fn create_window(
        &self,
        width: u16,
        height: u16,
        name: &str,
        fullscreen: bool,
    ) -> Result<WindowHandle, String> {
        match self {
            Self::Wayland(d) => d
                .create_window(width, height, name, fullscreen)
                .map(|surface| WindowHandle::Wayland(surface as usize)),
            Self::X11(d) => d
                .create_window(width, height, name, fullscreen)
                .map(WindowHandle::X11),
        }
    }

    fn map(&self, handle: WindowHandle) {
        match (self, handle) {
            (Self::Wayland(d), WindowHandle::Wayland(_)) => d.map(),
            (Self::X11(d), WindowHandle::X11(xid)) => d.map(xid),
            _ => {}
        }
    }
}

fn display() -> Result<&'static DisplayServer, String> {
    static DISPLAY: OnceLock<Result<DisplayServer, String>> = OnceLock::new();
    DISPLAY
        .get_or_init(DisplayServer::open)
        .as_ref()
        .map_err(Clone::clone)
}

pub fn title_window() -> Option<NativeWindow> {
    let window = (*WINDOW.lock().unwrap_or_else(|e| e.into_inner()))?;
    match (display().ok()?, window.handle) {
        (DisplayServer::Wayland(d), WindowHandle::Wayland(surface)) => {
            Some(NativeWindow::Wayland {
                display: d.raw_display(),
                surface: surface as *mut c_void,
            })
        }
        (DisplayServer::X11(d), WindowHandle::X11(xid)) => Some(NativeWindow::X11 {
            connection: d.connection(),
            window: xid,
        }),
        _ => None,
    }
}

/// A window or surface of the display, not the title's, for `f` to ask a Vulkan surface of it what it offers.
pub fn with_probe_surface<R>(f: impl FnOnce(NativeWindow) -> R) -> Option<R> {
    let made = match display().ok()? {
        DisplayServer::Wayland(d) => d.with_bare_surface(|surface| {
            f(NativeWindow::Wayland { display: d.raw_display(), surface })
        }),
        DisplayServer::X11(d) => d.with_bare_window(|window| {
            f(NativeWindow::X11 { connection: d.connection(), window })
        }),
    };
    made.map_err(|error| tracing::warn!(%error, "no probe surface")).ok()
}

pub fn screen_size() -> Option<(u32, u32)> {
    let (w, h) = display().ok()?.screen_size();
    (w > 0 && h > 0).then_some((u32::from(w), u32::from(h)))
}

pub fn set_fullscreen(fullscreen: bool) {
    // Read before the mode's lock: window creation records the mode under the window's lock.
    let handle = title_handle();
    let Ok(display) = display() else { return };
    change_mode(&FULLSCREEN, ModeChange::Set(fullscreen), |fullscreen| match (display, handle) {
        (DisplayServer::Wayland(d), _) => d.set_fullscreen(fullscreen),
        (DisplayServer::X11(d), Some(WindowHandle::X11(w))) => d.set_fullscreen(w, fullscreen),
        (DisplayServer::X11(_), _) => {}
    });
}

pub fn client_size() -> Option<(u32, u32)> {
    match display().ok()? {
        DisplayServer::Wayland(d) => d.client_size(),
        DisplayServer::X11(_) => None,
    }
}

pub fn size_line() -> Option<String> {
    match display().ok()? {
        DisplayServer::Wayland(d) => Some(d.size_line()),
        DisplayServer::X11(_) => None,
    }
}

fn title_handle() -> Option<WindowHandle> {
    WINDOW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|w| w.handle)
}

pub fn focused() -> bool {
    let Some(handle) = title_handle() else {
        return false;
    };
    match (display().ok(), handle) {
        (Some(DisplayServer::Wayland(d)), WindowHandle::Wayland(_)) => d.focused(),
        (Some(DisplayServer::X11(d)), WindowHandle::X11(xid)) => d.focus() == Some(xid),
        _ => false,
    }
}

pub fn keys_down() -> Vec<u8> {
    match display().ok() {
        Some(DisplayServer::Wayland(d)) => d.keys_down(),
        Some(DisplayServer::X11(d)) => d
            .keymap()
            .map(|keymap| crate::keys::held(&keymap))
            .unwrap_or_default(),
        None => Vec::new(),
    }
}

pub fn pointer() -> Option<Pointer> {
    match (display().ok()?, title_handle()?) {
        (DisplayServer::Wayland(d), WindowHandle::Wayland(_)) => d.pointer(),
        (DisplayServer::X11(d), WindowHandle::X11(xid)) => d.pointer(xid).map(|p| {
            let side = X11_SIDE.load(Ordering::Relaxed);
            Pointer {
                side: [side & 1 != 0, side & 2 != 0],
                ..p
            }
        }),
        _ => None,
    }
}

pub fn take_wheel() -> i32 {
    match display().ok() {
        Some(DisplayServer::Wayland(d)) => d.take_wheel(),
        Some(DisplayServer::X11(_)) => X11_WHEEL.swap(0, Ordering::Relaxed),
        None => 0,
    }
}

pub fn warp_pointer(x: i32, y: i32) -> Option<(i32, i32)> {
    match (display().ok()?, title_handle()?) {
        (DisplayServer::X11(d), WindowHandle::X11(xid)) => {
            d.warp_pointer(xid, i16::try_from(x).ok()?, i16::try_from(y).ok()?);
            d.pointer(xid).filter(|p| p.same_screen).map(|p| (p.x, p.y))
        }
        _ => None,
    }
}

pub fn hide_cursor(hidden: bool) {
    match (display().ok(), title_handle()) {
        (Some(DisplayServer::Wayland(d)), Some(WindowHandle::Wayland(_))) => d.hide_cursor(hidden),
        (Some(DisplayServer::X11(d)), Some(WindowHandle::X11(xid))) => d.hide_cursor(xid, hidden),
        _ => {}
    }
}

/// Engages or releases pointer lock (on Wayland, `zwp_pointer_constraints_v1`
/// + hidden cursor; on X11, hidden cursor so Xwayland locks warps).
pub fn set_pointer_locked(locked: bool) {
    match (display().ok(), title_handle()) {
        (Some(DisplayServer::Wayland(d)), Some(WindowHandle::Wayland(_))) => {
            d.set_pointer_locked(locked)
        }
        (Some(DisplayServer::X11(d)), Some(WindowHandle::X11(xid))) => d.hide_cursor(xid, locked),
        _ => {}
    }
}

/// On Wayland, where the locked pointer appears once released, in the title window's surface
/// coordinates (it takes effect at the next present; Wayland lets no client place the pointer
/// otherwise). False elsewhere: X11 places a pointer with [`warp_pointer`].
pub fn set_cursor_position_hint(x: f64, y: f64) -> bool {
    match (display().ok(), title_handle()) {
        (Some(DisplayServer::Wayland(d)), Some(WindowHandle::Wayland(_))) => {
            d.set_cursor_position_hint(x, y);
            true
        }
        _ => false,
    }
}

pub fn set_pointer_confined(confined: bool) -> bool {
    match (display().ok(), title_handle()) {
        (Some(DisplayServer::Wayland(d)), Some(WindowHandle::Wayland(_))) => {
            d.set_pointer_confined(confined);
            true
        }
        _ => false,
    }
}

pub fn take_pointer_delta() -> Option<(i32, i32)> {
    match display().ok()? {
        DisplayServer::Wayland(d) => Some(d.take_pointer_delta()),
        DisplayServer::X11(_) => None,
    }
}

/// # Safety
/// `class` is null or a `WNDCLASSEXA` whose class name is null, an atom or
/// a NUL-terminated string.
pub unsafe extern "win64" fn RegisterClassExA(class: *const WNDCLASSEXA) -> u16 {
    // SAFETY: the caller's contract.
    let Some(class) = (unsafe { class.as_ref() }) else {
        return 0;
    };
    if class.cbSize as usize != size_of::<WNDCLASSEXA>() || class.lpfnWndProc == 0 {
        return 0;
    }
    // SAFETY: the caller's contract.
    let Some(name) = (unsafe { class_name(class.lpszClassName) }) else {
        return 0;
    };
    register(name, class.lpfnWndProc)
}

fn register(name: String, procedure: usize) -> u16 {
    let mut classes = CLASSES.lock().unwrap_or_else(|e| e.into_inner());
    if classes.iter().any(|c| c.name == name) {
        return 0;
    }
    // Registered classes take atoms from 0xC000 up, as on Windows.
    let atom = 0xC000 + classes.len() as u16;
    tracing::info!(
        name,
        atom,
        procedure = format_args!("{procedure:#x}"),
        "window class registered"
    );
    classes.push(Class {
        name,
        atom,
        procedure,
    });
    atom
}

unsafe fn class_name(name: *const c_char) -> Option<String> {
    if (name as usize) <= 0xFFFF {
        return None;
    }
    // SAFETY: the caller's contract: a NUL-terminated string.
    Some(
        unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .to_lowercase(),
    )
}

unsafe fn class_procedure(class: *const c_char) -> Option<usize> {
    let classes = CLASSES.lock().unwrap_or_else(|e| e.into_inner());
    let found = if (class as usize) <= 0xFFFF {
        classes
            .iter()
            .find(|c| usize::from(c.atom) == class as usize)
    } else {
        // SAFETY: the caller's contract.
        let name = unsafe { class_name(class) }?;
        classes.iter().find(|c| c.name == name)
    };
    found.map(|c| c.procedure)
}

/// # Safety
/// `code` points at 7 readable bytes, and if they are such a jump, its slot
/// is a readable `usize`.
unsafe fn jumps_to(code: *const u8, target: usize) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let code = if *code == 0x48 { code.add(1) } else { code };
        if *code != 0xFF || *code.add(1) != 0x25 {
            return false;
        }
        let rel = code.add(2).cast::<i32>().read_unaligned();
        let slot = code.add(6).wrapping_offset(rel as isize).cast::<usize>();
        pengvin_probe::target(slot.read_unaligned()) == target
    }
}

fn fit(w: i32, h: i32, screen: (u16, u16)) -> (u16, u16) {
    let (aw, ah) = (i32::from(screen.0), i32::from(screen.1));
    if w <= 0 || h <= 0 {
        return (aw.max(1) as u16, ah.max(1) as u16);
    }
    if w <= aw && h <= ah {
        return (w as u16, h as u16);
    }
    let scale = f64::min(f64::from(aw) / f64::from(w), f64::from(ah) / f64::from(h));
    (
        ((f64::from(w) * scale) as i32).max(1) as u16,
        ((f64::from(h) * scale) as i32).max(1) as u16,
    )
}

static ICON: &[u8] = include_bytes!("../../pengvin-hle/src/icon.ico");

/// `_NET_WM_ICON` cardinals: per 32-bit BMP image in [`ICON`], width, height, then ARGB pixels top row
/// first; the 256 x 256 PNG image is left out.
pub(crate) fn icon_cardinals() -> Vec<u32> {
    icon_cardinals_from(ICON)
}

fn icon_cardinals_from(ico: &[u8]) -> Vec<u32> {
    let word = |bytes: &[u8], at: usize| {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let count = ico
        .get(4..6)
        .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
    let mut out = Vec::new();
    for entry in (0..usize::from(count)).map(|i| 6 + 16 * i) {
        let (Some(size), Some(offset)) = (word(ico, entry + 8), word(ico, entry + 12)) else {
            break;
        };
        let Some(image) = ico.get(offset as usize..(offset as usize).saturating_add(size as usize))
        else {
            continue;
        };
        // A BITMAPINFOHEADER: 40 bytes, the width, twice the height (the colours, then a mask),
        // 32 bits a pixel, no compression; the pixels follow it, the bottom row first.
        let (Some(40), Some(width), Some(doubled)) =
            (word(image, 0), word(image, 4), word(image, 8))
        else {
            continue;
        };
        let bits = image.get(14..16).map(|b| u16::from_le_bytes([b[0], b[1]]));
        let (width, height) = (width as usize, doubled as usize / 2);
        if bits != Some(32) || word(image, 16) != Some(0) || width == 0 || width > 256 {
            continue;
        }
        if height == 0 || height > 256 || doubled % 2 != 0 {
            continue;
        }
        let Some(pixels) = image.get(40..40 + width * height * 4) else {
            continue;
        };
        out.extend([width as u32, height as u32]);
        // Little-endian BGRA bytes are ARGB words.
        for row in pixels.chunks_exact(width * 4).rev() {
            out.extend(
                row.as_chunks::<4>().0.iter()
                    .map(|p| u32::from_le_bytes([p[0], p[1], p[2], p[3]])),
            );
        }
    }
    out
}

pub(crate) fn fullscreen_output() -> Option<String> {
    crate::settings::settings().monitor.as_ref().map(|monitor| monitor.as_str().to_owned())
}

/// The handle the title's window gets; any nonzero value works, since the
/// title only passes it back to [`ShowWindow`].
const TITLE_HWND: usize = 0x10010;

/// # Safety
/// `class` is an atom or a NUL-terminated string; the class's procedure
/// points at readable code (it is the title's).
pub unsafe extern "win64" fn CreateWindowExA(
    ex_style: u32,
    class: *const c_char,
    _name: *const c_char,
    style: u32,
    _x: i32,
    _y: i32,
    width: i32,
    height: i32,
    parent: usize,
    _menu: usize,
    _instance: usize,
    _param: *const c_void,
) -> usize {
    if parent != 0 {
        tracing::error!(
            parent,
            "CreateWindowExA: child windows are not supported natively"
        );
        return 0;
    }
    // SAFETY: the caller's contract.
    let Some(procedure) = (unsafe { class_procedure(class) }) else {
        tracing::error!("CreateWindowExA: unknown window class");
        return 0;
    };
    // SAFETY: the caller's contract.
    if !unsafe { jumps_to(procedure as *const u8, DefWindowProcA as *const () as usize) } {
        tracing::error!(
            procedure = format_args!("{procedure:#x}"),
            "CreateWindowExA: the class procedure is not `jmp [DefWindowProcA]`; this title \
             handles window messages, which the native window does not deliver"
        );
        return 0;
    }
    let mut slot = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_some() {
        tracing::error!("CreateWindowExA: a second top-level window is not supported natively");
        return 0;
    }
    let display = match display() {
        Ok(d) => d,
        Err(e) => {
            tracing::error!(e, "CreateWindowExA: no display server");
            return 0;
        }
    };
    let fullscreen = crate::settings::settings().fullscreen;
    let (w, h) = fit(width, height, display.screen_size());
    let handle = match display.create_window(w, h, "PengVIn", fullscreen) {
        Ok(handle) => handle,
        Err(e) => {
            tracing::error!(e, "CreateWindowExA: native window not created");
            return 0;
        }
    };
    let (backend, id) = match handle {
        WindowHandle::Wayland(surface) => ("wayland", surface),
        WindowHandle::X11(xid) => ("x11", xid as usize),
    };
    // The title's size is its outer size on Windows; here it is the client size.
    tracing::info!(
        backend,
        width,
        height,
        client = ?(w, h),
        style = format_args!("{style:#x}"),
        ex_style = format_args!("{ex_style:#x}"),
        fullscreen,
        id = format_args!("{id:#x}"),
        "title window created"
    );
    *slot = Some(Window {
        hwnd: TITLE_HWND,
        handle,
        thread: crate::thread::GetCurrentThreadId(),
    });
    change_mode(&FULLSCREEN, ModeChange::Open(fullscreen), |_| {});
    drop(slot);
    pump_events(display, handle);
    TITLE_HWND
}

fn pump_events(display: &'static DisplayServer, handle: WindowHandle) {
    match (display, handle) {
        (DisplayServer::Wayland(display), WindowHandle::Wayland(_)) => {
            pengvin_linux::thread::spawn(
                pengvin_linux::thread::Class::Io,
                "wayland events",
                0,
                move || {
                    while let Some(event) = display.wait_event() {
                        match event {
                            wayland::Event::Close => crate::psm::end_title("window closed"),
                            wayland::Event::ToggleFullscreen => {
                                let fullscreen = change_mode(&FULLSCREEN, ModeChange::Toggle, |fullscreen| {
                                    display.set_fullscreen(fullscreen)
                                });
                                tracing::info!(?fullscreen, "native Wayland window toggled fullscreen");
                            }
                        }
                    }
                    crate::psm::end_title("lost the Wayland connection");
                },
            )
            .expect("spawn the Wayland event thread");
        }
        (DisplayServer::X11(display), WindowHandle::X11(xid)) => {
            pengvin_linux::thread::spawn(
                pengvin_linux::thread::Class::Io,
                "x11 events",
                0,
                move || {
                    let mut return_down = false;
                    let mut last_return_release_time: Option<u32> = None;
                    while let Some(event) = display.wait_event() {
                        match event {
                            x11::Event::Close(window) if window == xid => {
                                crate::psm::end_title("window closed")
                            }
                            x11::Event::KeyPress {
                                window,
                                keycode,
                                state,
                                time,
                            } if window == xid && keycode == x11::KEYCODE_RETURN => {
                                if !return_down && last_return_release_time != Some(time) {
                                    return_down = true;
                                    if (state & x11::MOD1_MASK) != 0 {
                                        let fullscreen = change_mode(&FULLSCREEN, ModeChange::Toggle, |fullscreen| {
                                            display.set_fullscreen(xid, fullscreen)
                                        });
                                        tracing::info!(?fullscreen, "native X11 window toggled fullscreen");
                                    }
                                }
                            }
                            x11::Event::KeyRelease {
                                window,
                                keycode,
                                time,
                            } if window == xid && keycode == x11::KEYCODE_RETURN => {
                                return_down = false;
                                last_return_release_time = Some(time);
                            }
                            x11::Event::Button {
                                window,
                                button,
                                pressed,
                            } if window == xid => x11_button(button, pressed),
                            x11::Event::Focus { window, focused } if window == xid => {
                                x11::keep_display_on(focused)
                            }
                            x11::Event::Error { code, sequence } => {
                                tracing::warn!(code, sequence, "X request refused")
                            }
                            _ => {}
                        }
                    }
                    crate::psm::end_title("lost the X connection");
                },
            )
            .expect("spawn the X event thread");
        }
        _ => {}
    }
}

pub extern "win64" fn ShowWindow(hwnd: usize, show: i32) -> i32 {
    let window = *WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some(window) = window.filter(|w| w.hwnd == hwnd) else {
        return 0;
    };
    // `show` is honoured as "show" whatever its value: the title has one
    // window and shows it once.
    tracing::info!(show, "title window shown");
    if let Ok(display) = display() {
        display.map(window.handle);
    }
    i32::from(SHOWN.swap(true, Ordering::Relaxed))
}

pub extern "win64" fn PeekMessageA(
    _msg: *mut c_void,
    _hwnd: usize,
    _min: u32,
    _max: u32,
    _remove: u32,
) -> i32 {
    static TOLD: std::sync::Once = std::sync::Once::new();
    TOLD.call_once(|| tracing::info!("PeekMessageA: the native queue is always empty"));
    0
}

pub extern "win64" fn TranslateMessage(_msg: *const c_void) -> i32 {
    0
}

pub extern "win64" fn DispatchMessageA(_msg: *const c_void) -> isize {
    0
}

/// Never reached by the title while the queue is empty; `WM_NCCREATE` says
/// yes, as on Windows, everything else 0.
pub extern "win64" fn DefWindowProcA(
    _hwnd: usize,
    msg: u32,
    _wparam: usize,
    _lparam: isize,
) -> isize {
    isize::from(msg == WM_NCCREATE)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
pub struct MONITORINFO {
    pub cbSize: u32,
    pub rcMonitor: RECT,
    pub rcWork: RECT,
    pub dwFlags: u32,
}

const MONITORINFOF_PRIMARY: u32 = 1;
const MONITOR_DEFAULTTOPRIMARY: u32 = 1;
const MONITOR_DEFAULTTONEAREST: u32 = 2;
const MONITOR_TAG: usize = 0x4d4f_4e00_0000_0000;

fn unanswered(call: &'static str, what: &str) {
    static SAID: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&call) {
        said.push(call);
        tracing::error!(call, what, "USER32: this host cannot answer, and the call fails");
    }
}

fn title(hwnd: usize) -> Option<Window> {
    (*WINDOW.lock().unwrap_or_else(|e| e.into_inner())).filter(|w| w.hwnd == hwnd)
}

fn x11_window(hwnd: usize, call: &'static str) -> Option<(&'static x11::Display, u32)> {
    let handle = title(hwnd)?.handle;
    match (display().ok()?, handle) {
        (DisplayServer::X11(d), WindowHandle::X11(xid)) => Some((d, xid)),
        _ => {
            unanswered(call, "a Wayland surface has no position on a screen");
            None
        }
    }
}

/// # Safety
/// `callback` is null or a function `EnumWindows` may call with `param`.
pub unsafe extern "win64" fn EnumWindows(callback: Option<unsafe extern "win64" fn(usize, isize) -> i32>, param: isize) -> i32 {
    let Some(callback) = callback else {
        return 0;
    };
    if title(TITLE_HWND).is_none() {
        return 1;
    }
    // SAFETY: the caller's callback, called as `EnumWindows` does.
    i32::from(unsafe { callback(TITLE_HWND, param) } != 0)
}

/// # Safety
/// `process` is null or writable.
pub unsafe extern "win64" fn GetWindowThreadProcessId(hwnd: usize, process: *mut u32) -> u32 {
    let Some(window) = title(hwnd) else {
        return 0;
    };
    if !process.is_null() {
        // SAFETY: the caller's contract.
        unsafe { *process = crate::thread::GetCurrentProcessId() };
    }
    window.thread
}

pub extern "win64" fn IsWindowVisible(hwnd: usize) -> i32 {
    i32::from(title(hwnd).is_some() && SHOWN.load(Ordering::Relaxed))
}

/// # Safety
/// `rect` is null or writable.
pub unsafe extern "win64" fn GetClientRect(hwnd: usize, rect: *mut RECT) -> i32 {
    let size = title(hwnd).and_then(|w| match (display().ok()?, w.handle) {
        (DisplayServer::X11(d), WindowHandle::X11(xid)) => d.size(xid).map(|(w, h)| (i32::from(w), i32::from(h))),
        (DisplayServer::Wayland(d), WindowHandle::Wayland(_)) => d.client_size().map(|(w, h)| (w as i32, h as i32)),
        _ => None,
    });
    let Some((right, bottom)) = size.filter(|_| !rect.is_null()) else {
        return 0;
    };
    // SAFETY: the caller's contract.
    unsafe { *rect = RECT { left: 0, top: 0, right, bottom } };
    1
}

/// # Safety
/// `point` is null or a writable `POINT`.
pub unsafe extern "win64" fn ClientToScreen(hwnd: usize, point: *mut [i32; 2]) -> i32 {
    let Some((d, xid)) = x11_window(hwnd, "ClientToScreen") else {
        return 0;
    };
    // SAFETY: the caller's contract.
    let Some(point) = (unsafe { point.as_mut() }) else {
        return 0;
    };
    let (Ok(x), Ok(y)) = (i16::try_from(point[0]), i16::try_from(point[1])) else {
        return 0;
    };
    let Some((x, y)) = d.to_root(xid, x, y) else {
        return 0;
    };
    *point = [x, y];
    1
}

fn pick(monitors: &[x11::Monitor], window: RECT, flags: u32) -> Option<&x11::Monitor> {
    let overlap = |m: &x11::Monitor| {
        let w = (window.right.min(m.x + m.width) - window.left.max(m.x)).max(0);
        let h = (window.bottom.min(m.y + m.height) - window.top.max(m.y)).max(0);
        i64::from(w) * i64::from(h)
    };
    let gap = |m: &x11::Monitor| {
        let dx = (m.x - window.right).max(window.left - (m.x + m.width)).max(0);
        let dy = (m.y - window.bottom).max(window.top - (m.y + m.height)).max(0);
        i64::from(dx) * i64::from(dx) + i64::from(dy) * i64::from(dy)
    };
    match monitors.iter().filter(|m| overlap(m) > 0).max_by_key(|m| overlap(m)) {
        Some(m) => Some(m),
        None if flags == MONITOR_DEFAULTTOPRIMARY => monitors.iter().find(|m| m.primary),
        None if flags == MONITOR_DEFAULTTONEAREST => monitors.iter().min_by_key(|m| gap(m)),
        None => None,
    }
}

fn monitors(call: &'static str, d: &x11::Display) -> Option<Vec<x11::Monitor>> {
    let monitors = d.monitors().filter(|m| !m.is_empty());
    if monitors.is_none() {
        unanswered(call, "the X server lists no monitors (RandR 1.5)");
    }
    monitors
}

pub extern "win64" fn MonitorFromWindow(hwnd: usize, flags: u32) -> usize {
    const CALL: &str = "MonitorFromWindow";
    let Some((d, xid)) = x11_window(hwnd, CALL) else {
        return 0;
    };
    let (Some((left, top)), Some((w, h)), Some(monitors)) = (d.to_root(xid, 0, 0), d.size(xid), monitors(CALL, d)) else {
        return 0;
    };
    let window = RECT { left, top, right: left + i32::from(w), bottom: top + i32::from(h) };
    pick(&monitors, window, flags).map_or(0, |m| MONITOR_TAG | m.name as usize)
}

/// # Safety
/// `info` is null or a writable `MONITORINFO` whose `cbSize` is set.
pub unsafe extern "win64" fn GetMonitorInfoW(monitor: usize, info: *mut MONITORINFO) -> i32 {
    const CALL: &str = "GetMonitorInfoW";
    // SAFETY: the caller's contract.
    let Some(info) = (unsafe { info.as_mut() }) else {
        return 0;
    };
    if info.cbSize != size_of::<MONITORINFO>() as u32 {
        if info.cbSize == size_of::<MONITORINFO>() as u32 + 64 {
            unanswered(CALL, "a monitor's Windows device name");
        }
        return 0;
    }
    if (monitor & !0xffff_ffff) != MONITOR_TAG {
        return 0;
    }
    let Ok(DisplayServer::X11(d)) = display() else {
        return 0;
    };
    let Some(m) = monitors(CALL, d).and_then(|all| all.into_iter().find(|m| m.name as usize == (monitor & 0xffff_ffff))) else {
        return 0;
    };
    let Some([x, y, w, h]) = d.work_area() else {
        unanswered(CALL, "the work area: the window manager publishes no _NET_WORKAREA");
        return 0;
    };
    info.rcMonitor = RECT { left: m.x, top: m.y, right: m.x + m.width, bottom: m.y + m.height };
    info.rcWork = RECT {
        left: m.x.max(x),
        top: m.y.max(y),
        right: info.rcMonitor.right.min(x + w),
        bottom: info.rcMonitor.bottom.min(y + h),
    };
    info.dwFlags = if m.primary { MONITORINFOF_PRIMARY } else { 0 };
    1
}

/// # Safety
/// `rect` is null or writable.
pub unsafe extern "win64" fn OffsetRect(rect: *mut RECT, dx: i32, dy: i32) -> i32 {
    // SAFETY: the caller's contract.
    let Some(r) = (unsafe { rect.as_mut() }) else {
        return 0;
    };
    *r = RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy };
    1
}

/// # Safety
/// `a` and `b` are null or readable.
pub unsafe extern "win64" fn EqualRect(a: *const RECT, b: *const RECT) -> i32 {
    // SAFETY: the caller's contract.
    unsafe { i32::from(a.as_ref().zip(b.as_ref()).is_some_and(|(a, b)| a == b)) }
}

pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    let addr = match name {
        "EnumWindows" => EnumWindows as *const () as usize,
        "GetWindowThreadProcessId" => GetWindowThreadProcessId as *const () as usize,
        "IsWindowVisible" => IsWindowVisible as *const () as usize,
        "GetClientRect" => GetClientRect as *const () as usize,
        "ClientToScreen" => ClientToScreen as *const () as usize,
        "MonitorFromWindow" => MonitorFromWindow as *const () as usize,
        "GetMonitorInfoW" => GetMonitorInfoW as *const () as usize,
        "OffsetRect" => OffsetRect as *const () as usize,
        "EqualRect" => EqualRect as *const () as usize,
        "RegisterClassExA" => RegisterClassExA as *const () as usize,
        "CreateWindowExA" => CreateWindowExA as *const () as usize,
        "ShowWindow" => ShowWindow as *const () as usize,
        "PeekMessageA" => PeekMessageA as *const () as usize,
        "TranslateMessage" => TranslateMessage as *const () as usize,
        "DispatchMessageA" => DispatchMessageA as *const () as usize,
        "DefWindowProcA" => DefWindowProcA as *const () as usize,
        _ => return None,
    };
    Some(addr)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened(fullscreen: bool) -> Mutex<FullscreenMode> {
        let mode = Mutex::new(FullscreenMode { boot: None, now: None });
        change_mode(&mode, ModeChange::Open(fullscreen), |_| {});
        mode
    }

    #[test]
    fn alt_enter_after_a_menu_change_toggles_from_the_mode_the_menu_set() {
        // Arrange: opened fullscreen, then the menu picked windowed.
        let mode = opened(true);
        change_mode(&mode, ModeChange::Set(false), |_| {});
        let left_boot = mode.lock().unwrap().changed();

        // Act
        let mut sent = None;
        change_mode(&mode, ModeChange::Toggle, |fullscreen| sent = Some(fullscreen));

        // Assert: Alt+Enter goes back to fullscreen, which is the boot mode again.
        assert!(left_boot, "windowed after a fullscreen boot is a change");
        assert_eq!(sent, Some(true));
        assert!(!mode.lock().unwrap().changed());
    }

    #[test]
    fn a_mode_change_records_and_sends_before_alt_enter_can_read_it() {
        // Arrange: opened fullscreen; the menu's windowed request is being sent.
        let mode = opened(true);
        let mut sent = Vec::new();
        let mut toggle_could_run = None;

        // Act: while the menu's request is on its way, see whether Alt+Enter could take the mode.
        change_mode(&mode, ModeChange::Set(false), |fullscreen| {
            toggle_could_run = Some(mode.try_lock().is_ok());
            sent.push(fullscreen);
        });
        change_mode(&mode, ModeChange::Toggle, |fullscreen| sent.push(fullscreen));

        // Assert: Alt+Enter waits for the send, so the recorded mode is the last one sent.
        assert_eq!(toggle_could_run, Some(false), "the record and its send are one step");
        assert_eq!(sent, [false, true]);
        assert_eq!(mode.lock().unwrap().now, sent.last().copied());
    }
}
