#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{c_char, c_void};

use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, NOT_SUPPORTED, Object, add_ref, missing, put, text,
};

pub(crate) const HDR_PROVIDER: Guid = Guid::new(
    0x03f0_fe74,
    0xfdd9,
    0x4e5c,
    [0xb6, 0x30, 0xf9, 0x33, 0x9c, 0x47, 0xac, 0xc5],
);
pub(crate) const HDR_IID: Guid = Guid::new(
    0x35f0_7670,
    0x706e,
    0x4bfb,
    [0x94, 0x76, 0x09, 0x07, 0x98, 0xc5, 0xeb, 0xf3],
);
pub(crate) const SHELL: Guid = Guid::new(
    0x1b33_9674,
    0x328d,
    0x4283,
    [0xa2, 0x00, 0x31, 0x71, 0xf1, 0x8d, 0x36, 0x39],
);
pub(crate) const CAPTURE_PROVIDER: Guid = Guid::new(
    0xa4f1_aee2,
    0x4bf1,
    0x4485,
    [0xb0, 0x08, 0xa7, 0xc2, 0x6d, 0x52, 0xac, 0x27],
);
pub(crate) const CAPTURE_IID_2026: Guid = Guid::new(
    0x22e6_72d7,
    0xb4e3,
    0x406c,
    [0xbd, 0x50, 0x8f, 0x0d, 0x25, 0x23, 0x6f, 0x9e],
);

pub(crate) static HDR_OBJECT: Object = Object::new("hdr", &HDR_VTABLE);
pub(crate) static SHELL_OBJECT: Object = Object::new("shell", &SHELL_VTABLE);
pub(crate) static CAPTURE_OBJECT: Object = Object::new("capture", &CAPTURE_VTABLE);

pub(crate) const INTERFACES: &[Interface] = &[
    (HDR_PROVIDER, HDR_IID, &HDR_OBJECT),
    (SHELL, SHELL, &SHELL_OBJECT),
    (CAPTURE_PROVIDER, CAPTURE_IID_2026, &CAPTURE_OBJECT),
];

type This = *const Object;

extern "win64" fn try_enable_hdr(_: This, preference: u32, info: *mut c_void) -> u32 {
    if !pengvin_gpu::settings::settings().hdr.on {
        tracing::info!(preference, "HDR mode: disabled (SDR presentation)");
        return 2;
    }
    let window = pengvin_win32::window::title_window().is_some();
    let offered = pengvin_gpu::vk::probe_hdr10_surface();
    let Some(nits) = hdr_mode(info, offered.then(|| *pengvin_gpu::vk::hdr_settings())) else {
        tracing::info!(preference, window, "HDR mode: disabled (SDR presentation)");
        return 2;
    };
    tracing::info!(
        preference,
        window,
        reports_luminance = !info.is_null(),
        minimum_nits = nits[0],
        peak_nits = nits[1],
        full_frame_nits = nits[2],
        "HDR mode: enabled (the display offers HDR10)"
    );
    1
}

/// Writes `XDisplayHdrModeInfo` min, peak and full-frame nits to `info`. The peak is pre-scale (203-nit white maps to paper white).
fn hdr_mode(info: *mut c_void, settings: Option<pengvin_gpu::vk::HdrSettings>) -> Option<[f32; 3]> {
    let settings = settings?;
    let nits = [
        pengvin_gpu::vk::hdr_settings::MIN_LUMINANCE_NITS,
        settings.title_peak(),
        settings.title_full_frame(),
    ];
    if !info.is_null() {
        // SAFETY: the title supplies the output buffer for XDisplayHdrModeInfo.
        unsafe { info.cast::<[f32; 3]>().write_unaligned(nits) };
    }
    Some(nits)
}

extern "win64" fn launch_uri(_: This, _user: *const c_void, uri: *const c_char) -> HRESULT {
    tracing::info!(uri = text(uri).unwrap_or_default(), "URI not launched");
    NOT_SUPPORTED
}

static DEFERRAL: u8 = 0;

extern "win64" fn acquire_deferral(_: This, out: *mut *mut c_void) -> HRESULT {
    tracing::debug!("display deferral acquired");
    put(out, (&raw const DEFERRAL).cast_mut().cast())
}

extern "win64" fn close_deferral(_: This, _handle: *mut c_void) {
    tracing::debug!("display deferral closed");
}

// shortcut: screenshots fail as if capture were unavailable.
extern "win64" fn take_screenshot(_: This, _user: *const c_void, _result: *mut c_void) -> HRESULT {
    tracing::info!("screenshot not taken");
    NOT_SUPPORTED
}

static HDR_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),
    try_enable_hdr as *const (), // 0x20
]);

static SHELL_VTABLE: Methods<6> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    launch_uri as *const (),       // 0x18
    acquire_deferral as *const (), // 0x20
    close_deferral as *const (),   // 0x28
]);

static CAPTURE_VTABLE: Methods<6> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),    // 0x18 diagnostic screenshot
    missing::<4> as *const (),    // 0x20 diagnostic clip
    take_screenshot as *const (), // 0x28
]);

#[cfg(test)]
mod tests {
    use super::*;

    /// The shell vtable must cover 0x20 and 0x28: a short table let the title read into `CAPTURE_OBJECT` (SIGSEGV).
    #[test]
    fn shell_deferral_slots_answer() {
        assert_eq!(SHELL_VTABLE.0[0x20 / 8], acquire_deferral as *const ());
        assert_eq!(SHELL_VTABLE.0[0x28 / 8], close_deferral as *const ());
        let (acquire, close) = (acquire_deferral, close_deferral);
        let mut handle = std::ptr::null_mut();
        assert_eq!(acquire(&SHELL_OBJECT, &mut handle), 0);
        assert!(!handle.is_null());
        close(&SHELL_OBJECT, handle);
    }
}
