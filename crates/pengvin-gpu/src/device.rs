
use std::ffi::c_void;
use std::sync::{Arc, OnceLock};

use pengvin_linux::wait::Event;

use crate::d3d12x::dxgi;
use crate::object::{
    self, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, HRESULT, Iid, Object, S_FALSE, S_OK, Table, This,
    guid, guid_text,
};
use crate::{frame, query, resource, root, signature};

const UNSUPPORTED: HRESULT = 0x887A_0004_u32 as i32;

extern "win64" fn set_debug_error_filter(_: This, _: u32, _: u32) -> HRESULT {
    S_OK
}

pub static IID: Iid = guid(
    0x189819f1,
    0x1db6,
    0x4b57,
    [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
);

const LEVEL_IIDS: [Iid; 9] = [
    guid(
        0x77acce80,
        0x638e,
        0x4e65,
        [0x88, 0x95, 0xc1, 0xf2, 0x33, 0x86, 0x86, 0x3e],
    ),
    guid(
        0x30baa41e,
        0xb15b,
        0x475c,
        [0xa0, 0xbb, 0x1a, 0xf5, 0xc5, 0xb6, 0x43, 0x28],
    ),
    guid(
        0x81dadc15,
        0x2bad,
        0x4392,
        [0x93, 0xc5, 0x10, 0x13, 0x45, 0xc4, 0xaa, 0x98],
    ),
    guid(
        0xe865df17,
        0xa9ee,
        0x46f9,
        [0xa4, 0x63, 0x30, 0x98, 0x31, 0x5a, 0xa2, 0xe5],
    ),
    guid(
        0x8b4f173b,
        0x2fea,
        0x4b80,
        [0x8f, 0x58, 0x43, 0x07, 0x19, 0x1a, 0xb9, 0x5d],
    ),
    guid(
        0xc70b221b,
        0x40e4,
        0x4a17,
        [0x89, 0xaf, 0x02, 0x5a, 0x07, 0x27, 0xa6, 0xdc],
    ),
    guid(
        0x5c014b53,
        0x68a1,
        0x4b9b,
        [0x8b, 0xd1, 0xdd, 0x60, 0x46, 0xb9, 0x35, 0x8b],
    ),
    guid(
        0x728f1fa2,
        0xea11,
        0x4a9f,
        [0x9b, 0x52, 0x9b, 0x42, 0xa4, 0x84, 0xd5, 0xc9],
    ),
    guid(
        0x5405c344,
        0xd457,
        0x444e,
        [0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39],
    ),
];

pub(crate) fn is_device(iid: *const Iid) -> bool {
    object::is(iid, &[IID]) || object::is(iid, &LEVEL_IIDS)
}

/// The interface version these layouts were checked against (2.4). Both
/// Minecraft (March 2022) and the title (April 2026) pass it.
pub const CHECKED_VERSION: u32 = 0x0002_0004;

#[repr(C)]
struct Parameters {
    _version: u32,
    _debug_flags: u32,
    graphics_ring: u32,
    _offchip_tessellation: u64,
    graphics_scratch: u32,
    compute_scratch: u32,
    no_geometry_rings: u32,
    no_tessellation_rings: u32,
    no_dxr: u32,
    _no_break_batch_events: u32,
    _dxr_stack: u64,
    _dxr_stack_bytes: u32,
    flags: u32,
    _paper_white_nits: u32,
    _no_segment_chaining: u32,
    amplification_args: u32,
    amplification_payload: u32,
}
const _: () = assert!(size_of::<Parameters>() == 80);
const _: () = assert!(std::mem::offset_of!(Parameters, amplification_args) == 72);

const HIGHEST_FEATURE_LEVEL: u32 = 0xc200;

#[repr(C)]
pub(crate) struct Device {
    object: Object,
    null_constant_buffer: u64,
    /// Byte 0 non-zero: calls the title would otherwise inline come to the
    /// table. The rest is reserved.
    out_of_line: [u32; 16],
    event_resolver: OnceLock<Arc<dyn EventResolver>>,
}
const _: () = assert!(std::mem::offset_of!(Device, event_resolver) == 0x58);

pub(crate) static DEVICE: Device = Device {
    object: Object::new(&FUNCTIONS),
    null_constant_buffer: 0,
    out_of_line: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    event_resolver: OnceLock::new(),
};

pub trait EventResolver: Send + Sync {
    fn resolve_event(&self, handle: *mut c_void) -> Option<Arc<Event>>;
}

pub(crate) fn event_resolver(parent: This) -> Option<Arc<dyn EventResolver>> {
    if parent == device() {
        DEVICE.event_resolver.get().cloned()
    } else {
        None
    }
}

/// # Safety
///
/// `parameters` is null or points to the title's device parameters: a readable version word and,
/// for the version checked, the whole parameter block. `iid` is null or a readable [`Iid`];
/// `out` is null or valid to write the device to.
pub unsafe fn create_with_event_resolver(
    resolver: Arc<dyn EventResolver>,
    adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    DEVICE.event_resolver.get_or_init(|| resolver);
    // SAFETY: the caller's pointers, passed on unchanged.
    unsafe { create(adapter, parameters, iid, out) }
}

pub(crate) fn device() -> This {
    (&raw const DEVICE).cast()
}

/// # Safety
///
/// `parameters` is null or points to the title's device parameters: a readable version word and,
/// for the version checked, the whole parameter block. `iid` is null or a readable [`Iid`];
/// `out` is null or valid to write the device to.
pub unsafe extern "win64" fn create(
    _adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if parameters.is_null() || iid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its parameters and an id.
    let (version, iid) = unsafe { (parameters.read(), &*iid) };
    tracing::info!(version = format_args!("{version:#x}"), "D3D12.X device");
    if version != CHECKED_VERSION {
        tracing::warn!(
            version = format_args!("{version:#x}"),
            "device layouts were checked against {CHECKED_VERSION:#x} only"
        );
    } else {
        let p = unsafe { parameters.cast::<Parameters>().read_unaligned() };
        let size = |bytes: u32| (bytes != u32::MAX).then_some(bytes);
        tracing::info!(
            amplification_args = ?size(p.amplification_args),
            amplification_payload = ?size(p.amplification_payload),
            graphics_ring = ?size(p.graphics_ring),
            graphics_scratch = ?size(p.graphics_scratch),
            compute_scratch = ?size(p.compute_scratch),
            no_geometry_rings = p.no_geometry_rings != 0,
            no_tessellation_rings = p.no_tessellation_rings != 0,
            no_dxr = p.no_dxr != 0,
            flags = format_args!("{:#x}", p.flags),
            "device parameters (None: the default size)"
        );
    }
    if !is_device(iid) {
        tracing::warn!(iid = %guid_text(iid), "device created as an unknown interface");
        return E_NOINTERFACE;
    }
    if out.is_null() {
        return S_FALSE;
    }
    if *iid == LEVEL_IIDS[8] {
        NEWER.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    object::answer(object::DEVICE, iid, Some(device()), out)
}

/// shortcut: the creation interface is the only sign of the newer layouts
/// we have (the title, April 2026, versus Minecraft, March 2022);
/// look for a better one if a title breaks the rule.
static NEWER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn newer() -> bool {
    NEWER.load(std::sync::atomic::Ordering::Relaxed)
}


/// Boot-trace gate (RT-init investigation): `PENGVIN_RT_TRACE` set and not
/// "0" enables one info line per traced call. Default off: no behavior change.
fn rt_trace() -> bool {
    match std::env::var("PENGVIN_RT_TRACE") {
        Ok(v) => {
            let v = v.trim();
            !v.is_empty() && v != "0"
        }
        Err(_) => false,
    }
}

extern "win64" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = if is_device(iid) {
        Some(this)
    } else if object::is(iid, &dxgi::DEVICE_IIDS) {
        Some(dxgi::device())
    } else {
        None
    };
    let hr = object::answer(object::DEVICE, iid, found, out);
    if rt_trace() {
        let iid_text = if iid.is_null() {
            "null".to_string()
        } else {
            guid_text(unsafe { &*iid })
        };
        tracing::info!(
            iid = %iid_text,
            outcome = if found.is_some() { "answered" } else { "none" },
            hr = format_args!("{hr:#x}"),
            "RT_TRACE device QueryInterface"
        );
    }
    hr
}

#[repr(C)]
pub struct VirtualMemory {
    flags: u32,
    page_table_pages: u32,
    preserved_bytes: u32,
    lowest: u64,
    highest: u64,
}
const _: () = assert!(size_of::<VirtualMemory>() == 0x20);

/// allocation. The inputs size console structures we do not have; the
/// range out is all of user space, since GPU addresses are CPU addresses.
///
/// # Safety
///
/// `config` is null or a [`VirtualMemory`] valid to read and write, not in use elsewhere for
/// the call.
pub unsafe extern "win64" fn configure_virtual_memory(config: *mut VirtualMemory) -> HRESULT {
    // SAFETY: the title passes its configuration (null is tolerated).
    let Some(config) = (unsafe { config.as_mut() }) else {
        return E_INVALIDARG;
    };
    tracing::info!(
        flags = config.flags,
        page_table_pages = config.page_table_pages,
        preserved_bytes = config.preserved_bytes,
        "graphics virtual memory"
    );
    (config.lowest, config.highest) = user_space();
    S_OK
}

fn user_space() -> (u64, u64) {
    (0x1_0000, 0x7fff_fffe_ffff)
}

extern "win64" fn node_count(_: This) -> u32 {
    1
}

#[repr(C)]
struct FeatureLevels {
    count: u32,
    requested: *const u32,
    highest: u32,
}

/// Feature query 0, what an RDNA 2 GPU reports. The console's layout has
/// one field more than PC's (index 11).
const OPTIONS: [u32; 16] = [
    1,  // double-precision shader operations
    1,  // output-merger logic operations
    2,  // minimum precision: 16-bit
    3,  // tiled resources tier
    3,  // resource binding tier
    1,  // stencil reference from pixel shaders
    1,  // typed UAV loads of more formats
    1,  // rasterizer-ordered views
    3,  // conservative rasterization tier
    40, // GPU address bits per resource
    0,  // 64 KiB standard swizzle
    0,  // console-only field
    0,  // cross-node sharing tier
    0,  // cross-adapter row-major textures
    1,  // viewport and render target index from any stage
    2,  // resource heap tier
];

extern "win64" fn check_feature_support(
    _: This,
    feature: u32,
    data: *mut c_void,
    size: u32,
) -> HRESULT {
    const OPTIONS_QUERY: u32 = 0;
    const ARCHITECTURE: u32 = 1;
    const FEATURE_LEVELS: u32 = 2;
    const FORMAT_SUPPORT: u32 = 3;
    const MULTISAMPLE: u32 = 4;
    let expected = match feature {
        OPTIONS_QUERY => size_of_val(&OPTIONS),
        ARCHITECTURE => 16,
        FEATURE_LEVELS => size_of::<FeatureLevels>(),
        FORMAT_SUPPORT => 12,
        MULTISAMPLE => 16,
        _ => {
            tracing::warn!(feature, size, "device feature query not implemented");
            return E_NOTIMPL;
        }
    };
    if data.is_null() || size as usize != expected {
        return E_INVALIDARG;
    }
    match feature {
        OPTIONS_QUERY => {
            // SAFETY: checked size and non-null.
            unsafe { data.cast::<[u32; 16]>().write_unaligned(OPTIONS) };
            S_OK
        }
        ARCHITECTURE => {
            // SAFETY: checked size and non-null.
            let a = unsafe { &mut *data.cast::<[u32; 4]>() };
            if a[0] != 0 {
                return E_INVALIDARG;
            }
            a[1..].copy_from_slice(&[0, 1, 1]);
            S_OK
        }
        FORMAT_SUPPORT => {
            // SAFETY: checked size and non-null.
            let q = unsafe { &mut *data.cast::<[u32; 3]>() };
            // shortcut: every use of every format; answer from the host
            // device once there is one.
            q[1] = 0x7fff_ffff;
            q[2] = 0xffff;
            S_OK
        }
        MULTISAMPLE => {
            // SAFETY: checked size and non-null.
            let q = unsafe { &mut *data.cast::<[u32; 4]>() };
            q[3] = u32::from(matches!(q[1], 1 | 2 | 4 | 8));
            S_OK
        }
        _ => feature_levels(data),
    }
}

fn feature_levels(data: *mut c_void) -> HRESULT {
    // SAFETY: the caller checked size and non-null.
    let query = unsafe { &mut *data.cast::<FeatureLevels>() };
    if query.requested.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes `count` levels.
    let requested = unsafe { std::slice::from_raw_parts(query.requested, query.count as usize) };
    match requested
        .iter()
        .copied()
        .filter(|&l| l <= HIGHEST_FEATURE_LEVEL)
        .max()
    {
        Some(level) => {
            query.highest = level;
            S_OK
        }
        None => UNSUPPORTED,
    }
}

extern "win64" fn removed_reason(_: This) -> HRESULT {
    if let Some(why) = crate::d3d12x::lost() {
        return why;
    }
    S_OK
}

/// IUnknown 3, object methods 4, device methods 76 (0x18-0x290), then the
/// methods `ID3D12Device1` to `ID3D12Device8` add, in order: 3, 1, 3, 6, 9,
/// 1, 2, 9 (0x298-0x3a0, the console's own among them), then those of
/// `ID3D12Device9` to `ID3D12Device11`, whose console layout is unknown.
pub(crate) static FUNCTIONS: Table<160> = {
    let mut f = object::d3d12_object(object::missing_table::<{ object::DEVICE }, 160>());
    f[0] = query_interface as *const ();
    f[7] = node_count as *const ();
    f[13] = check_feature_support as *const ();
    f[16] = root::create as *const ();
    f[25] = resource::allocation_info as *const ();
    f[26] = resource::custom_heap_properties as *const ();
    f[27] = resource::create_committed as *const ();
    f[28] = resource::create_heap as *const ();
    f[29] = resource::create_placed as *const ();
    f[37] = removed_reason as *const ();
    f[38] = resource::copyable_footprints as *const ();
    f[39] = query::create as *const ();
    f[41] = signature::create as *const ();
    f[69] = set_debug_error_filter as *const ();
    f[74] = resource::register_page_pool as *const ();
    f[75] = resource::unregister_page_pool as *const ();
    f[76] = resource::create_committed as *const ();
    f[78] = frame::set_interval as *const ();
    f[79] = frame::schedule as *const ();
    f[80] = frame::wait as *const ();
    f[81] = frame::statistics as *const ();
    f[108] = resource::allocation_info2 as *const ();
    f[127] = resource::create_committed3 as *const ();
    f[133] = resource::create_at_address as *const ();
    let f = crate::d3d12x::device_methods(f);
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;

    fn create_as(iid: &Iid) -> (HRESULT, This) {
        let mut parameters = [0u32; size_of::<Parameters>() / 4];
        parameters[0] = CHECKED_VERSION;
        let mut device = std::ptr::null();
        // SAFETY: the parameter block and the out slot are locals; `iid` is a reference.
        let hr = unsafe { create(std::ptr::null(), parameters.as_ptr(), iid, &mut device) };
        (hr, device)
    }

    #[test]
    fn creation_hands_out_the_device() {
        let (hr, device) = create_as(&IID);
        assert_eq!(hr, S_OK);
        assert_eq!(device, super::device());
        // The title tests byte 0x18 before inlining a device call.
        // SAFETY: the device is 0x58 bytes.
        assert_ne!(unsafe { device.cast::<u8>().add(0x18).read() }, 0);
        assert_eq!(create_as(&[0; 16]).0, E_NOINTERFACE);
        assert_eq!(
            slot::<extern "win64" fn(This) -> u32>(device, 0x38)(device),
            1
        );
        let missing = slot::<extern "win64" fn() -> HRESULT>(device, 0xf0);
        assert_eq!(missing(), E_NOTIMPL);
    }

    #[test]
    fn newer_device_levels_are_the_same_device() {
        let (hr, device) = create_as(&LEVEL_IIDS[8]);
        assert_eq!((hr, device), (S_OK, super::device()));
        let mut same = std::ptr::null();
        assert_eq!(query_interface(device, &LEVEL_IIDS[4], &mut same), S_OK);
        assert_eq!(same, device);
        let missing = slot::<extern "win64" fn() -> HRESULT>(device, 0x3a0);
        assert_eq!(missing(), E_NOTIMPL);
    }

    #[test]
    fn the_device_is_found_at_every_level_through_dxgi() {
        type Get = extern "win64" fn(This, *const Iid, *mut This) -> HRESULT;
        let dxgi = dxgi::device();
        let query = slot::<Get>(dxgi, 0);
        for iid in std::iter::once(&IID).chain(&LEVEL_IIDS) {
            let mut found = std::ptr::null();
            assert_eq!(query(dxgi, iid, &mut found), S_OK, "{iid:02x?}");
            assert_eq!(found, device());
        }
    }

    #[test]
    fn feature_levels_pick_the_highest_supported() {
        type Check = extern "win64" fn(This, u32, *mut c_void, u32) -> HRESULT;
        let device = device();
        let check = slot::<Check>(device, 0x68);
        let query = |levels: &[u32], size| {
            let mut query = FeatureLevels {
                count: levels.len() as u32,
                requested: levels.as_ptr(),
                highest: 0,
            };
            let hr = check(device, 2, (&raw mut query).cast(), size);
            (hr, query.highest)
        };
        let levels = [0xb000, 0xb100, 0xc000, 0xc100, 0xd000];
        assert_eq!(query(&levels, 0x18), (S_OK, 0xc100));
        assert_eq!(query(&levels, 0x10).0, E_INVALIDARG);
        assert_eq!(query(&levels[4..], 0x18).0, UNSUPPORTED);
    }
}
