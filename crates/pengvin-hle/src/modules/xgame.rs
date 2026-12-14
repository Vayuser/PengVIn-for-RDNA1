#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_char, c_void};

use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing, put, text, token,
};
use crate::runtime;

pub(crate) const TITLE_PROVIDER: Guid = Guid::new(
    0x973a_344e,
    0x24bf,
    0x4d0f,
    [0x84, 0x57, 0x56, 0xc5, 0x34, 0x89, 0x2b, 0x29],
);
/// As Minecraft (2022) asks for it.
pub(crate) const TITLE_IID: Guid = Guid::new(
    0x2549_f142,
    0x6419,
    0x4a06,
    [0x97, 0xb5, 0x93, 0x1a, 0xab, 0x7c, 0x2f, 0x34],
);
pub(crate) const FEATURES: Guid = Guid::new(
    0x8836_fe87,
    0xedb9,
    0x4fe3,
    [0x8d, 0xad, 0x05, 0xf0, 0xd2, 0xcd, 0x5b, 0x40],
);
pub(crate) const INVITES: Guid = Guid::new(
    0x0651_aae2,
    0x4012,
    0x4077,
    [0xbf, 0x84, 0x8b, 0x90, 0x97, 0x09, 0x0e, 0x2c],
);
pub(crate) const EVENTS: Guid = Guid::new(
    0xbbfb_dcc7,
    0xbfe7,
    0x409b,
    [0xa5, 0xca, 0xed, 0xf0, 0x54, 0x96, 0x0b, 0x4d],
);

pub(crate) static TITLE_OBJECT: Object = Object::new("title", &TITLE_VTABLE);
pub(crate) static FEATURES_OBJECT: Object = Object::new("features", &FEATURES_VTABLE);
pub(crate) static INVITES_OBJECT: Object = Object::new("invites", &INVITES_VTABLE);
pub(crate) static EVENTS_OBJECT: Object = Object::new("events", &EVENTS_VTABLE);

pub(crate) const INTERFACES: &[Interface] = &[
    (TITLE_PROVIDER, TITLE_IID, &TITLE_OBJECT),
    (FEATURES, FEATURES, &FEATURES_OBJECT),
    (INVITES, INVITES, &INVITES_OBJECT),
    (EVENTS, EVENTS, &EVENTS_OBJECT),
];

type This = *const Object;

extern "win64" fn title_id(_: This, out: *mut u32) -> HRESULT {
    put(out, runtime::title().id)
}

/// Ends the title (suspended first) and `execv`s this process again with the title's arguments after `--`; never returns.
extern "win64" fn launch_new_game(
    _: This,
    exe: *const c_char,
    args: *const c_char,
    _user: *const c_void,
) {
    let (exe, args) = (
        text(exe).unwrap_or_default(),
        text(args).unwrap_or_default(),
    );
    tracing::info!(exe, args, "XLaunchNewGame");
    let current = runtime::main_image()
        .and_then(runtime::image_path)
        .unwrap_or_default();
    let ours: Vec<_> = std::env::args_os().skip(1).collect();
    let command = relaunch_args(ours, current.as_os_str(), &exe, &args);
    pengvin_win32::psm::end_title_then(
        "XLaunchNewGame",
        pengvin_win32::psm::Then::Exec(command),
    );
    loop {
        std::thread::park();
    }
}

fn relaunch_args(
    ours: Vec<std::ffi::OsString>,
    current: &std::ffi::OsStr,
    exe: &str,
    args: &str,
) -> Vec<std::ffi::OsString> {
    let mut out: Vec<_> = ours.into_iter().take_while(|a| a != "--").collect();
    // `runtime` makes the image path absolute when it maps the title; normalise `exe` the same way, or a relaunch runs the old executable.
    if !exe.is_empty()
        && let Some(slot) = out.iter_mut().find(|a| {
            a.as_os_str() == current
                || std::path::absolute(a).is_ok_and(|p| p.as_os_str() == current)
        })
    {
        // The title names files as Windows does (`G:\game.exe`); a name that finds no file is passed on as is.
        *slot = pengvin_win32::fs::resolve_path(exe, pengvin_win32::fs::ResolveMode::Existing)
            .map_or_else(|_| exe.into(), Into::into);
    }
    if !args.trim().is_empty() {
        out.push("--".into());
        out.extend(split_args(args).into_iter().map(Into::into));
    }
    out
}

/// Double-quoted strings stay together (including empty ones); `'` is ordinary text, as in Windows command lines.
fn split_args(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in args.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if !quoted && c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(current);
    }
    out
}

/// Runtime area numbers served; not threads (17) or game streaming (21).
const AVAILABLE: [u32; 20] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 19, 20,
];

extern "win64" fn is_feature_available(_: This, feature: u32) -> bool {
    AVAILABLE.contains(&feature)
}

extern "win64" fn register(
    _: This,
    _queue: *const c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    put(out, token())
}
extern "win64" fn unregister(_: This, _token: u64, _wait: bool) -> bool {
    true
}

extern "win64" fn write_event(
    _: This,
    _user: *const c_void,
    _service_config: *const c_char,
    _session: *const c_char,
    name: *const c_char,
    _dimensions: *const c_char,
    _measurements: *const c_char,
) -> HRESULT {
    if !name.is_null() {
        // SAFETY: a non-null name is a NUL-terminated string.
        let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
        tracing::debug!(%name, "game event dropped");
    }
    S_OK
}

static TITLE_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    title_id as *const (),        // 0x18
    launch_new_game as *const (), // 0x20
]);

static FEATURES_VTABLE: Methods<4> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    is_feature_available as *const (), // 0x18
]);

static INVITES_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    register as *const (),   // 0x18
    unregister as *const (), // 0x20
]);

static EVENTS_VTABLE: Methods<4> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    write_event as *const (), // 0x18
]);
