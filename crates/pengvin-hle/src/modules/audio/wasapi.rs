#![allow(non_snake_case)]

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use pengvin_probe::Mutex;

use pengvin_win32::com::{
    E_NOTIMPL, E_POINTER, Guid, register_activate_audio_interface_async, register_class_factory,
};

use super::sink::{AudioSink, AudioSpec, SinkBackend, SampleFormat};
use crate::modules::xgameruntime::{HRESULT, S_OK};

pub mod spatial;

pub const S_FALSE: HRESULT = 1;
pub const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
pub const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
pub const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
pub const E_NOTFOUND: HRESULT = 0x8007_0490_u32 as i32;
pub const STG_E_ACCESSDENIED: HRESULT = 0x8003_0005_u32 as i32;

pub const AUDCLNT_E_NOT_INITIALIZED: HRESULT = 0x8889_0001_u32 as i32;
pub const AUDCLNT_E_ALREADY_INITIALIZED: HRESULT = 0x8889_0002_u32 as i32;
pub const AUDCLNT_E_NOT_STOPPED: HRESULT = 0x8889_0005_u32 as i32;
pub const AUDCLNT_E_BUFFER_TOO_LARGE: HRESULT = 0x8889_0006_u32 as i32;
pub const AUDCLNT_E_OUT_OF_ORDER: HRESULT = 0x8889_0007_u32 as i32;
pub const AUDCLNT_E_UNSUPPORTED_FORMAT: HRESULT = 0x8889_0008_u32 as i32;
pub const AUDCLNT_E_INVALID_SIZE: HRESULT = 0x8889_0009_u32 as i32;
pub const AUDCLNT_E_EVENTHANDLE_NOT_EXPECTED: HRESULT = 0x8889_0011_u32 as i32;
pub const AUDCLNT_E_EVENTHANDLE_NOT_SET: HRESULT = 0x8889_0014_u32 as i32;

pub const IID_IUNKNOWN: Guid = Guid::from_fields(
    0x0000_0000,
    0x0000,
    0x0000,
    [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
);
pub const CLSID_MMDEVICE_ENUMERATOR: Guid = Guid::from_fields(
    0xBCDE_0395,
    0xE52F,
    0x467C,
    [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
);
pub const IID_IMMDEVICE_ENUMERATOR: Guid = Guid::from_fields(
    0xA956_64D2,
    0x9614,
    0x4F35,
    [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
);
pub const IID_IMMDEVICE_COLLECTION: Guid = Guid::from_fields(
    0x0BD7_A1BE,
    0x7A1A,
    0x44DB,
    [0x83, 0x97, 0xCC, 0x53, 0x92, 0x38, 0x7B, 0x5E],
);
pub const IID_IMMDEVICE: Guid = Guid::from_fields(
    0xD666_063F,
    0x1587,
    0x4E43,
    [0x81, 0xF1, 0xB9, 0x48, 0xE8, 0x07, 0x36, 0x3F],
);
pub const IID_IPROPERTY_STORE: Guid = Guid::from_fields(
    0x886D_8EEB,
    0x8CF2,
    0x4446,
    [0x8D, 0x02, 0xCD, 0xBA, 0x1D, 0xBD, 0xCF, 0x99],
);
pub const IID_IAUDIO_CLIENT: Guid = Guid::from_fields(
    0x1CB9_AD4C,
    0xDBFA,
    0x4C32,
    [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
);
pub const IID_IAUDIO_CLIENT2: Guid = Guid::from_fields(
    0x7267_78CD,
    0xF60A,
    0x4EDA,
    [0x82, 0xDE, 0xE4, 0x76, 0x10, 0xCD, 0x78, 0xAA],
);
pub const IID_IAUDIO_CLIENT3: Guid = Guid::from_fields(
    0x7ED4_EE07,
    0x8E67,
    0x4CD4,
    [0x8C, 0x1A, 0x2B, 0x7A, 0x59, 0x87, 0xAD, 0x42],
);
pub const IID_IAUDIO_RENDER_CLIENT: Guid = Guid::from_fields(
    0xF294_ACFC,
    0x3146,
    0x4483,
    [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2],
);
pub const IID_IAUDIO_CLOCK: Guid = Guid::from_fields(
    0xCD63_314F,
    0x3FBA,
    0x4A1B,
    [0x81, 0x2C, 0xEF, 0x96, 0x35, 0x87, 0x28, 0xE7],
);
pub const IID_IAUDIO_CLOCK2: Guid = Guid::from_fields(
    0x6F49_FF73,
    0x6727,
    0x49AC,
    [0xA0, 0x08, 0xD9, 0x8C, 0xF5, 0xE7, 0x00, 0x48],
);
pub const IID_ISIMPLE_AUDIO_VOLUME: Guid = Guid::from_fields(
    0x87CE_5498,
    0x68D6,
    0x44E5,
    [0x92, 0x15, 0x6D, 0xA4, 0x7E, 0xF8, 0x83, 0xD8],
);
pub const IID_IACTIVATE_AUDIO_INTERFACE_ASYNC_OPERATION: Guid = Guid::from_fields(
    0x72A2_2D78,
    0xCDE4,
    0x431D,
    [0xB8, 0xCC, 0x84, 0x3A, 0x71, 0x19, 0x9B, 0x6D],
);

pub const KSDATAFORMAT_SUBTYPE_PCM: Guid = Guid::from_fields(
    0x0000_0001,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
);
pub const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: Guid = Guid::from_fields(
    0x0000_0003,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
);

pub const E_RENDER: u32 = 0;
pub const E_CAPTURE: u32 = 1;
pub const E_ALL: u32 = 2;

pub const DEVICE_STATE_ACTIVE: u32 = 0x0000_0001;

pub const AUDCLNT_SHAREMODE_SHARED: u32 = 0;
pub const AUDCLNT_SHAREMODE_EXCLUSIVE: u32 = 1;

pub const AUDCLNT_STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
pub const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x0000_0002;
pub const AUDIOCLOCK_CHARACTERISTIC_FIXED_FREQ: u32 = 0x0000_0001;

pub const WAVE_FORMAT_PCM: u16 = 0x0001;
pub const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
pub const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

pub const VT_EMPTY: u16 = 0;
pub const VT_LPWSTR: u16 = 31;
pub const VT_BLOB: u16 = 65;

const DEFAULT_SAMPLE_RATE: u32 = 48_000;
/// 10 ms in 100 ns reference-time units.
const DEFAULT_DEVICE_PERIOD_HNS: i64 = 100_000;
/// 3 ms in 100 ns reference-time units.
const MIN_DEVICE_PERIOD_HNS: i64 = 30_000;
/// 200 ms maximum buffer duration in 100 ns units.
const MAX_BUFFER_DURATION_HNS: i64 = 2_000_000;
/// 100 ns units per second.
const HNS_PER_SEC: i64 = 10_000_000;

const DEFAULT_DEVICE_ID: &str = "{0.0.0.00000000}.{pengvin-native-render}";
const DEFAULT_FRIENDLY_NAME: &str = "PengVIn Native Audio";

#[repr(C, packed)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaveFormatEx {
    pub wFormatTag: u16,
    pub nChannels: u16,
    pub nSamplesPerSec: u32,
    pub nAvgBytesPerSec: u32,
    pub nBlockAlign: u16,
    pub wBitsPerSample: u16,
    pub cbSize: u16,
}

#[repr(C, packed)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaveFormatExtensible {
    pub format: WaveFormatEx,
    pub wValidBitsPerSample: u16,
    pub dwChannelMask: u32,
    pub sub_format: Guid,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropertyKey {
    pub fmtid: Guid,
    pub pid: u32,
}

pub const PKEY_DEVICE_FRIENDLY_NAME: PropertyKey = PropertyKey {
    fmtid: Guid::from_fields(
        0xA45C_254E,
        0xDF1C,
        0x4EFD,
        [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
    ),
    pid: 14,
};

pub const PKEY_DEVICE_INTERFACE_FRIENDLY_NAME: PropertyKey = PropertyKey {
    fmtid: Guid::from_fields(
        0x026E_516E,
        0xB814,
        0x414B,
        [0x83, 0xCD, 0x85, 0x6D, 0x6F, 0xEF, 0x48, 0x22],
    ),
    pid: 2,
};

pub const PKEY_AUDIO_ENGINE_DEVICE_FORMAT: PropertyKey = PropertyKey {
    fmtid: Guid::from_fields(
        0xF19F_064D,
        0x082C,
        0x4E27,
        [0xBC, 0x73, 0x68, 0x82, 0xA1, 0xBB, 0x8E, 0x4C],
    ),
    pid: 0,
};

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PropVariant {
    pub vt: u16,
    pub reserved1: u16,
    pub reserved2: u16,
    pub reserved3: u16,
    pub data0: u64,
    pub data1: u64,
}

fn co_task_mem_alloc(size: usize) -> *mut u8 {
    // SAFETY: `calloc` returns a valid zeroed allocation or null on OOM.
    unsafe { libc::calloc(1, size.max(1)).cast::<u8>() }
}

fn alloc_co_task_utf16(s: &str) -> *mut u16 {
    let units: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = units.len() * std::mem::size_of::<u16>();
    let ptr = co_task_mem_alloc(bytes).cast::<u16>();
    if !ptr.is_null() {
        // SAFETY: `ptr` has space for `units.len()` `u16` elements.
        unsafe { ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len()) };
    }
    ptr
}

/// The device's mix format: 48 kHz float, in the speaker layout the title mixes for
/// ([`super::speakers::layout`]: stereo, 5.1 or 7.1).
fn build_mix_format() -> WaveFormatExtensible {
    let layout = super::speakers::layout();
    let channels = layout.channels;
    let sample_rate = DEFAULT_SAMPLE_RATE;
    let bits_per_sample = 32u16;
    let block_align = channels * (bits_per_sample / 8);
    WaveFormatExtensible {
        format: WaveFormatEx {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE,
            nChannels: channels,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: sample_rate * u32::from(block_align),
            nBlockAlign: block_align,
            wBitsPerSample: bits_per_sample,
            cbSize: 22,
        },
        wValidBitsPerSample: bits_per_sample,
        dwChannelMask: layout.mask,
        sub_format: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

fn alloc_mix_format() -> *mut WaveFormatEx {
    let ptr = co_task_mem_alloc(std::mem::size_of::<WaveFormatExtensible>())
        .cast::<WaveFormatExtensible>();
    if !ptr.is_null() {
        // SAFETY: `ptr` has room for `WaveFormatExtensible`.
        unsafe { ptr::write_unaligned(ptr, build_mix_format()) };
    }
    ptr.cast::<WaveFormatEx>()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientSampleEncoding {
    F32,
    I16,
    I24,
    I32,
}

impl ClientSampleEncoding {
    const fn bytes_per_sample(self) -> usize {
        match self {
            Self::F32 | Self::I32 => 4,
            Self::I24 => 3,
            Self::I16 => 2,
        }
    }

    const fn sink_format(self) -> SampleFormat {
        match self {
            Self::I16 => SampleFormat::I16,
            Self::F32 | Self::I24 | Self::I32 => SampleFormat::F32,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ParsedFormat {
    sample_rate: u32,
    channels: u16,
    channel_mask: u32,
    block_align: usize,
    encoding: ClientSampleEncoding,
}

fn parse_wave_format(p_format: *const WaveFormatEx) -> Result<ParsedFormat, HRESULT> {
    if p_format.is_null() {
        return Err(E_POINTER);
    }
    // SAFETY: caller provides a valid `WAVEFORMATEX` pointer.
    let wfx = unsafe { ptr::read_unaligned(p_format) };
    let tag = wfx.wFormatTag;
    let channels = wfx.nChannels;
    let sample_rate = wfx.nSamplesPerSec;
    let bits = wfx.wBitsPerSample;

    if !(8_000..=192_000).contains(&sample_rate) || !(1..=8).contains(&channels) {
        return Err(AUDCLNT_E_UNSUPPORTED_FORMAT);
    }

    let mut channel_mask = 0;
    let encoding = match tag {
        WAVE_FORMAT_IEEE_FLOAT if bits == 32 => ClientSampleEncoding::F32,
        WAVE_FORMAT_PCM if bits == 16 => ClientSampleEncoding::I16,
        WAVE_FORMAT_PCM if bits == 24 => ClientSampleEncoding::I24,
        WAVE_FORMAT_PCM if bits == 32 => ClientSampleEncoding::I32,
        WAVE_FORMAT_EXTENSIBLE => {
            if wfx.cbSize < 22 {
                return Err(AUDCLNT_E_UNSUPPORTED_FORMAT);
            }
            // SAFETY: `cbSize >= 22` guarantees a full `WAVEFORMATEXTENSIBLE`.
            let ext = unsafe { ptr::read_unaligned(p_format.cast::<WaveFormatExtensible>()) };
            channel_mask = ext.dwChannelMask;
            if channel_mask != 0 && !super::speakers::supports(channels, channel_mask) {
                return Err(AUDCLNT_E_UNSUPPORTED_FORMAT);
            }
            let sub = ext.sub_format;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
                ClientSampleEncoding::F32
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM && bits == 16 {
                ClientSampleEncoding::I16
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM && bits == 24 {
                ClientSampleEncoding::I24
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM && bits == 32 {
                ClientSampleEncoding::I32
            } else {
                return Err(AUDCLNT_E_UNSUPPORTED_FORMAT);
            }
        }
        _ => return Err(AUDCLNT_E_UNSUPPORTED_FORMAT),
    };

    let expected_block_align = usize::from(channels) * encoding.bytes_per_sample();
    let block_align = if wfx.nBlockAlign != 0 {
        usize::from(wfx.nBlockAlign)
    } else {
        expected_block_align
    };
    if block_align != expected_block_align {
        return Err(AUDCLNT_E_UNSUPPORTED_FORMAT);
    }

    Ok(ParsedFormat {
        sample_rate,
        channels,
        channel_mask: if channel_mask == 0 {
            super::speakers::mask_for(channels)
        } else {
            channel_mask
        },
        block_align,
        encoding,
    })
}

fn hns_to_frames(hns: i64, sample_rate: u32) -> u32 {
    if hns <= 0 {
        return 0;
    }
    let frames = (hns as u128 * u128::from(sample_rate)).div_ceil(HNS_PER_SEC as u128);
    u32::try_from(frames).unwrap_or(u32::MAX)
}

fn frames_to_hns(frames: u32, sample_rate: u32) -> i64 {
    ((u128::from(frames) * HNS_PER_SEC as u128) / u128::from(sample_rate.max(1))) as i64
}

fn monotonic_qpc_100ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid `timespec` out pointer.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec as u64)
        .saturating_mul(10_000_000)
        .saturating_add((ts.tv_nsec as u64) / 100)
}

unsafe fn read_utf16_lossy(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: caller passes a NUL-terminated UTF-16 string.
    let len = unsafe { (0..).take_while(|&i| *ptr.add(i) != 0).count() };
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    String::from_utf16_lossy(slice)
}

pub(crate) fn guid_text(g: &Guid) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

pub(crate) fn refused(at: &'static str, iid: &Guid) {
    static SEEN: Mutex<Vec<(&'static str, Guid)>> = Mutex::new(Vec::new());
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.iter().any(|(a, g)| *a == at && g == iid) {
            return;
        }
        seen.push((at, *iid));
    }
    tracing::warn!(
        at,
        iid = %guid_text(iid),
        "audio: an interface asked for is refused with E_NOINTERFACE (once per place and interface)"
    );
}

fn com_add_ref(object: *mut c_void) -> u32 {
    let add_ref: extern "win64" fn(*mut c_void) -> u32 =
        unsafe { std::mem::transmute(*(*(object as *const *const usize)).add(1)) };
    add_ref(object)
}

fn com_release(object: *mut c_void) -> u32 {
    let release: extern "win64" fn(*mut c_void) -> u32 =
        unsafe { std::mem::transmute(*(*(object as *const *const usize)).add(2)) };
    release(object)
}

fn activated(iid: Guid, forced_backend: Option<SinkBackend>) -> Option<*mut c_void> {
    if iid == IID_IAUDIO_CLIENT || iid == IID_IAUDIO_CLIENT2 || iid == IID_IAUDIO_CLIENT3 {
        Some(new_audio_client(forced_backend).cast())
    } else if iid == spatial::IID_ISPATIAL_AUDIO_CLIENT
        || iid == spatial::IID_ISPATIAL_AUDIO_CLIENT2
    {
        Some(spatial::new_client(forced_backend))
    } else {
        None
    }
}

#[repr(C)]
pub struct IMMDeviceEnumeratorVtbl {
    pub QueryInterface: extern "win64" fn(*mut IMMDeviceEnumerator, *const Guid, *mut *mut c_void) -> HRESULT,
    pub AddRef: extern "win64" fn(*mut IMMDeviceEnumerator) -> u32,
    pub Release: extern "win64" fn(*mut IMMDeviceEnumerator) -> u32,
    pub EnumAudioEndpoints: extern "win64" fn(*mut IMMDeviceEnumerator, u32, u32, *mut *mut c_void) -> HRESULT,
    pub GetDefaultAudioEndpoint: extern "win64" fn(*mut IMMDeviceEnumerator, u32, u32, *mut *mut c_void) -> HRESULT,
    pub GetDevice: extern "win64" fn(*mut IMMDeviceEnumerator, *const u16, *mut *mut c_void) -> HRESULT,
    pub RegisterEndpointNotificationCallback: extern "win64" fn(*mut IMMDeviceEnumerator, *mut c_void) -> HRESULT,
    pub UnregisterEndpointNotificationCallback: extern "win64" fn(*mut IMMDeviceEnumerator, *mut c_void) -> HRESULT,
}

#[repr(C)]
pub struct IMMDeviceEnumerator {
    pub vtable: *const IMMDeviceEnumeratorVtbl,
    ref_count: AtomicU32,
    forced_backend: Option<SinkBackend>,
}

static DEVICE_ENUMERATOR_VTBL: IMMDeviceEnumeratorVtbl = IMMDeviceEnumeratorVtbl {
    QueryInterface: enumerator_query_interface,
    AddRef: enumerator_add_ref,
    Release: enumerator_release,
    EnumAudioEndpoints: enumerator_enum_audio_endpoints,
    GetDefaultAudioEndpoint: enumerator_get_default_audio_endpoint,
    GetDevice: enumerator_get_device,
    RegisterEndpointNotificationCallback: enumerator_register_notification,
    UnregisterEndpointNotificationCallback: enumerator_unregister_notification,
};

extern "win64" fn enumerator_query_interface(
    this: *mut IMMDeviceEnumerator,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = ptr::null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == IID_IUNKNOWN || iid == IID_IMMDEVICE_ENUMERATOR {
        enumerator_add_ref(this);
        unsafe { *ppv = this.cast() };
        S_OK
    } else {
        refused("IMMDeviceEnumerator::QueryInterface", &iid);
        E_NOINTERFACE
    }
}

extern "win64" fn enumerator_add_ref(this: *mut IMMDeviceEnumerator) -> u32 {
    // SAFETY: valid COM object pointer.
    unsafe { (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "win64" fn enumerator_release(this: *mut IMMDeviceEnumerator) -> u32 {
    // SAFETY: valid COM object pointer allocated via `Box::into_raw`.
    let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this) });
        0
    } else {
        prev - 1
    }
}

extern "win64" fn enumerator_enum_audio_endpoints(
    this: *mut IMMDeviceEnumerator,
    data_flow: u32,
    dw_state_mask: u32,
    pp_devices: *mut *mut c_void,
) -> HRESULT {
    if pp_devices.is_null() {
        return E_POINTER;
    }
    unsafe { *pp_devices = ptr::null_mut() };
    if data_flow > E_ALL {
        return E_INVALIDARG;
    }
    let forced_backend = unsafe { (*this).forced_backend };
    let count = if (data_flow == E_RENDER || data_flow == E_ALL)
        && (dw_state_mask & DEVICE_STATE_ACTIVE) != 0
    {
        1
    } else {
        0
    };
    let col = Box::new(IMMDeviceCollection {
        vtable: &DEVICE_COLLECTION_VTBL,
        ref_count: AtomicU32::new(1),
        count,
        forced_backend,
    });
    unsafe { *pp_devices = Box::into_raw(col).cast() };
    S_OK
}

extern "win64" fn enumerator_get_default_audio_endpoint(
    this: *mut IMMDeviceEnumerator,
    data_flow: u32,
    role: u32,
    pp_endpoint: *mut *mut c_void,
) -> HRESULT {
    if pp_endpoint.is_null() {
        return E_POINTER;
    }
    unsafe { *pp_endpoint = ptr::null_mut() };
    // ERole: eConsole (0), eMultimedia (1), eCommunications (2).
    if role > 2 || data_flow > E_CAPTURE {
        return E_INVALIDARG;
    }
    if data_flow == E_CAPTURE {
        return E_NOTFOUND;
    }
    let forced_backend = unsafe { (*this).forced_backend };
    let dev = Box::new(IMMDevice {
        vtable: &DEVICE_VTBL,
        ref_count: AtomicU32::new(1),
        forced_backend,
    });
    unsafe { *pp_endpoint = Box::into_raw(dev).cast() };
    S_OK
}

extern "win64" fn enumerator_get_device(
    this: *mut IMMDeviceEnumerator,
    pwstr_id: *const u16,
    pp_device: *mut *mut c_void,
) -> HRESULT {
    if pp_device.is_null() {
        return E_POINTER;
    }
    unsafe { *pp_device = ptr::null_mut() };
    if pwstr_id.is_null() {
        return E_POINTER;
    }
    let id = unsafe { read_utf16_lossy(pwstr_id) };
    if id != DEFAULT_DEVICE_ID {
        return E_NOTFOUND;
    }
    let forced_backend = unsafe { (*this).forced_backend };
    let dev = Box::new(IMMDevice {
        vtable: &DEVICE_VTBL,
        ref_count: AtomicU32::new(1),
        forced_backend,
    });
    unsafe { *pp_device = Box::into_raw(dev).cast() };
    S_OK
}

extern "win64" fn enumerator_register_notification(
    _this: *mut IMMDeviceEnumerator,
    p_client: *mut c_void,
) -> HRESULT {
    if p_client.is_null() {
        E_POINTER
    } else {
        S_OK
    }
}

extern "win64" fn enumerator_unregister_notification(
    _this: *mut IMMDeviceEnumerator,
    p_client: *mut c_void,
) -> HRESULT {
    if p_client.is_null() {
        E_POINTER
    } else {
        S_OK
    }
}

#[repr(C)]
pub struct IMMDeviceCollectionVtbl {
    pub QueryInterface: extern "win64" fn(*mut IMMDeviceCollection, *const Guid, *mut *mut c_void) -> HRESULT,
    pub AddRef: extern "win64" fn(*mut IMMDeviceCollection) -> u32,
    pub Release: extern "win64" fn(*mut IMMDeviceCollection) -> u32,
    pub GetCount: extern "win64" fn(*mut IMMDeviceCollection, *mut u32) -> HRESULT,
    pub Item: extern "win64" fn(*mut IMMDeviceCollection, u32, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
pub struct IMMDeviceCollection {
    pub vtable: *const IMMDeviceCollectionVtbl,
    ref_count: AtomicU32,
    count: u32,
    forced_backend: Option<SinkBackend>,
}

static DEVICE_COLLECTION_VTBL: IMMDeviceCollectionVtbl = IMMDeviceCollectionVtbl {
    QueryInterface: collection_query_interface,
    AddRef: collection_add_ref,
    Release: collection_release,
    GetCount: collection_get_count,
    Item: collection_item,
};

extern "win64" fn collection_query_interface(
    this: *mut IMMDeviceCollection,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = ptr::null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == IID_IUNKNOWN || iid == IID_IMMDEVICE_COLLECTION {
        collection_add_ref(this);
        unsafe { *ppv = this.cast() };
        S_OK
    } else {
        refused("IMMDeviceCollection::QueryInterface", &iid);
        E_NOINTERFACE
    }
}

extern "win64" fn collection_add_ref(this: *mut IMMDeviceCollection) -> u32 {
    unsafe { (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "win64" fn collection_release(this: *mut IMMDeviceCollection) -> u32 {
    let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this) });
        0
    } else {
        prev - 1
    }
}

extern "win64" fn collection_get_count(
    this: *mut IMMDeviceCollection,
    pc_devices: *mut u32,
) -> HRESULT {
    if pc_devices.is_null() {
        return E_POINTER;
    }
    unsafe { *pc_devices = (*this).count };
    S_OK
}

extern "win64" fn collection_item(
    this: *mut IMMDeviceCollection,
    n_device: u32,
    pp_device: *mut *mut c_void,
) -> HRESULT {
    if pp_device.is_null() {
        return E_POINTER;
    }
    unsafe { *pp_device = ptr::null_mut() };
    let count = unsafe { (*this).count };
    if n_device >= count {
        return E_INVALIDARG;
    }
    let forced_backend = unsafe { (*this).forced_backend };
    let dev = Box::new(IMMDevice {
        vtable: &DEVICE_VTBL,
        ref_count: AtomicU32::new(1),
        forced_backend,
    });
    unsafe { *pp_device = Box::into_raw(dev).cast() };
    S_OK
}

#[repr(C)]
pub struct IMMDeviceVtbl {
    pub QueryInterface: extern "win64" fn(*mut IMMDevice, *const Guid, *mut *mut c_void) -> HRESULT,
    pub AddRef: extern "win64" fn(*mut IMMDevice) -> u32,
    pub Release: extern "win64" fn(*mut IMMDevice) -> u32,
    pub Activate: extern "win64" fn(*mut IMMDevice, *const Guid, u32, *mut c_void, *mut *mut c_void) -> HRESULT,
    pub OpenPropertyStore: extern "win64" fn(*mut IMMDevice, u32, *mut *mut c_void) -> HRESULT,
    pub GetId: extern "win64" fn(*mut IMMDevice, *mut *mut u16) -> HRESULT,
    pub GetState: extern "win64" fn(*mut IMMDevice, *mut u32) -> HRESULT,
}

#[repr(C)]
pub struct IMMDevice {
    pub vtable: *const IMMDeviceVtbl,
    ref_count: AtomicU32,
    forced_backend: Option<SinkBackend>,
}

static DEVICE_VTBL: IMMDeviceVtbl = IMMDeviceVtbl {
    QueryInterface: device_query_interface,
    AddRef: device_add_ref,
    Release: device_release,
    Activate: device_activate,
    OpenPropertyStore: device_open_property_store,
    GetId: device_get_id,
    GetState: device_get_state,
};

extern "win64" fn device_query_interface(
    this: *mut IMMDevice,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = ptr::null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == IID_IUNKNOWN || iid == IID_IMMDEVICE {
        device_add_ref(this);
        unsafe { *ppv = this.cast() };
        S_OK
    } else {
        refused("IMMDevice::QueryInterface", &iid);
        E_NOINTERFACE
    }
}

extern "win64" fn device_add_ref(this: *mut IMMDevice) -> u32 {
    unsafe { (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "win64" fn device_release(this: *mut IMMDevice) -> u32 {
    let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this) });
        0
    } else {
        prev - 1
    }
}

extern "win64" fn device_activate(
    this: *mut IMMDevice,
    iid: *const Guid,
    _dw_cls_ctx: u32,
    _p_activation_params: *mut c_void,
    pp_interface: *mut *mut c_void,
) -> HRESULT {
    if pp_interface.is_null() {
        return E_POINTER;
    }
    unsafe { *pp_interface = ptr::null_mut() };
    if iid.is_null() {
        return E_POINTER;
    }
    let requested = unsafe { *iid };
    let forced_backend = unsafe { (*this).forced_backend };
    match activated(requested, forced_backend) {
        Some(interface) => {
            unsafe { *pp_interface = interface };
            S_OK
        }
        None => {
            refused("IMMDevice::Activate", &requested);
            E_NOINTERFACE
        }
    }
}

extern "win64" fn device_open_property_store(
    _this: *mut IMMDevice,
    _stgm_access: u32,
    pp_properties: *mut *mut c_void,
) -> HRESULT {
    if pp_properties.is_null() {
        return E_POINTER;
    }
    let store = Box::new(IPropertyStore {
        vtable: &PROPERTY_STORE_VTBL,
        ref_count: AtomicU32::new(1),
    });
    unsafe { *pp_properties = Box::into_raw(store).cast() };
    S_OK
}

extern "win64" fn device_get_id(_this: *mut IMMDevice, ppstr_id: *mut *mut u16) -> HRESULT {
    if ppstr_id.is_null() {
        return E_POINTER;
    }
    let ptr = alloc_co_task_utf16(DEFAULT_DEVICE_ID);
    if ptr.is_null() {
        return E_OUTOFMEMORY;
    }
    unsafe { *ppstr_id = ptr };
    S_OK
}

extern "win64" fn device_get_state(_this: *mut IMMDevice, pdw_state: *mut u32) -> HRESULT {
    if pdw_state.is_null() {
        return E_POINTER;
    }
    unsafe { *pdw_state = DEVICE_STATE_ACTIVE };
    S_OK
}

#[repr(C)]
pub struct IPropertyStoreVtbl {
    pub QueryInterface: extern "win64" fn(*mut IPropertyStore, *const Guid, *mut *mut c_void) -> HRESULT,
    pub AddRef: extern "win64" fn(*mut IPropertyStore) -> u32,
    pub Release: extern "win64" fn(*mut IPropertyStore) -> u32,
    pub GetCount: extern "win64" fn(*mut IPropertyStore, *mut u32) -> HRESULT,
    pub GetAt: extern "win64" fn(*mut IPropertyStore, u32, *mut PropertyKey) -> HRESULT,
    pub GetValue: extern "win64" fn(*mut IPropertyStore, *const PropertyKey, *mut PropVariant) -> HRESULT,
    pub SetValue: extern "win64" fn(*mut IPropertyStore, *const PropertyKey, *const PropVariant) -> HRESULT,
    pub Commit: extern "win64" fn(*mut IPropertyStore) -> HRESULT,
}

#[repr(C)]
pub struct IPropertyStore {
    pub vtable: *const IPropertyStoreVtbl,
    ref_count: AtomicU32,
}

static PROPERTY_STORE_VTBL: IPropertyStoreVtbl = IPropertyStoreVtbl {
    QueryInterface: propstore_query_interface,
    AddRef: propstore_add_ref,
    Release: propstore_release,
    GetCount: propstore_get_count,
    GetAt: propstore_get_at,
    GetValue: propstore_get_value,
    SetValue: propstore_set_value,
    Commit: propstore_commit,
};

const STORE_KEYS: &[PropertyKey] = &[
    PKEY_DEVICE_FRIENDLY_NAME,
    PKEY_DEVICE_INTERFACE_FRIENDLY_NAME,
    PKEY_AUDIO_ENGINE_DEVICE_FORMAT,
];

extern "win64" fn propstore_query_interface(
    this: *mut IPropertyStore,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = ptr::null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == IID_IUNKNOWN || iid == IID_IPROPERTY_STORE {
        propstore_add_ref(this);
        unsafe { *ppv = this.cast() };
        S_OK
    } else {
        refused("IPropertyStore::QueryInterface", &iid);
        E_NOINTERFACE
    }
}

extern "win64" fn propstore_add_ref(this: *mut IPropertyStore) -> u32 {
    unsafe { (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "win64" fn propstore_release(this: *mut IPropertyStore) -> u32 {
    let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this) });
        0
    } else {
        prev - 1
    }
}

extern "win64" fn propstore_get_count(_this: *mut IPropertyStore, c_props: *mut u32) -> HRESULT {
    if c_props.is_null() {
        return E_POINTER;
    }
    unsafe { *c_props = STORE_KEYS.len() as u32 };
    S_OK
}

extern "win64" fn propstore_get_at(
    _this: *mut IPropertyStore,
    i_prop: u32,
    p_key: *mut PropertyKey,
) -> HRESULT {
    if p_key.is_null() {
        return E_POINTER;
    }
    let Some(&key) = STORE_KEYS.get(i_prop as usize) else {
        return E_INVALIDARG;
    };
    unsafe { *p_key = key };
    S_OK
}

extern "win64" fn propstore_get_value(
    _this: *mut IPropertyStore,
    key: *const PropertyKey,
    pv: *mut PropVariant,
) -> HRESULT {
    if key.is_null() || pv.is_null() {
        return E_POINTER;
    }
    let k = unsafe { *key };
    let empty = PropVariant {
        vt: VT_EMPTY,
        reserved1: 0,
        reserved2: 0,
        reserved3: 0,
        data0: 0,
        data1: 0,
    };
    if k == PKEY_DEVICE_FRIENDLY_NAME || k == PKEY_DEVICE_INTERFACE_FRIENDLY_NAME {
        let wide = alloc_co_task_utf16(DEFAULT_FRIENDLY_NAME);
        if wide.is_null() {
            return E_OUTOFMEMORY;
        }
        unsafe {
            *pv = PropVariant {
                vt: VT_LPWSTR,
                data0: wide as usize as u64,
                ..empty
            };
        }
        S_OK
    } else if k == PKEY_AUDIO_ENGINE_DEVICE_FORMAT {
        let fmt_ptr = alloc_mix_format();
        if fmt_ptr.is_null() {
            return E_OUTOFMEMORY;
        }
        // Windows x64 BLOB layout: `cbSize: u32` (+ 4 bytes pad) in data0,
        // `pBlobData: *mut u8` in data1.
        unsafe {
            *pv = PropVariant {
                vt: VT_BLOB,
                data0: std::mem::size_of::<WaveFormatExtensible>() as u64,
                data1: fmt_ptr as usize as u64,
                ..empty
            };
        }
        S_OK
    } else {
        unsafe { *pv = empty };
        S_OK
    }
}

extern "win64" fn propstore_set_value(
    _this: *mut IPropertyStore,
    _key: *const PropertyKey,
    _propvar: *const PropVariant,
) -> HRESULT {
    STG_E_ACCESSDENIED
}

extern "win64" fn propstore_commit(_this: *mut IPropertyStore) -> HRESULT {
    STG_E_ACCESSDENIED
}

struct ActiveStream {
    sink: AudioSink,
    format: ParsedFormat,
    event_callback: bool,
    event_handle: Option<usize>,
    staging: Vec<u8>,
    pending_frames: u32,
}

struct AudioClientCore {
    forced_backend: Option<SinkBackend>,
    stream: Mutex<Option<ActiveStream>>,
}

#[repr(C)]
pub struct IAudioClient3Vtbl {
    // IUnknown (0..2)
    pub QueryInterface: extern "win64" fn(*mut IAudioClient, *const Guid, *mut *mut c_void) -> HRESULT,
    pub AddRef: extern "win64" fn(*mut IAudioClient) -> u32,
    pub Release: extern "win64" fn(*mut IAudioClient) -> u32,
    // IAudioClient (3..14)
    pub Initialize: extern "win64" fn(
        *mut IAudioClient,
        u32,
        u32,
        i64,
        i64,
        *const WaveFormatEx,
        *const Guid,
    ) -> HRESULT,
    pub GetBufferSize: extern "win64" fn(*mut IAudioClient, *mut u32) -> HRESULT,
    pub GetStreamLatency: extern "win64" fn(*mut IAudioClient, *mut i64) -> HRESULT,
    pub GetCurrentPadding: extern "win64" fn(*mut IAudioClient, *mut u32) -> HRESULT,
    pub IsFormatSupported: extern "win64" fn(
        *mut IAudioClient,
        u32,
        *const WaveFormatEx,
        *mut *mut WaveFormatEx,
    ) -> HRESULT,
    pub GetMixFormat: extern "win64" fn(*mut IAudioClient, *mut *mut WaveFormatEx) -> HRESULT,
    pub GetDevicePeriod: extern "win64" fn(*mut IAudioClient, *mut i64, *mut i64) -> HRESULT,
    pub Start: extern "win64" fn(*mut IAudioClient) -> HRESULT,
    pub Stop: extern "win64" fn(*mut IAudioClient) -> HRESULT,
    pub Reset: extern "win64" fn(*mut IAudioClient) -> HRESULT,
    pub SetEventHandle: extern "win64" fn(*mut IAudioClient, *mut c_void) -> HRESULT,
    pub GetService: extern "win64" fn(*mut IAudioClient, *const Guid, *mut *mut c_void) -> HRESULT,
    // IAudioClient2 (15..17)
    pub IsOffloadCapable: extern "win64" fn(*mut IAudioClient, u32, *mut i32) -> HRESULT,
    pub SetClientProperties: extern "win64" fn(*mut IAudioClient, *const c_void) -> HRESULT,
    pub GetBufferSizeLimits: extern "win64" fn(
        *mut IAudioClient,
        *const WaveFormatEx,
        i32,
        *mut i64,
        *mut i64,
    ) -> HRESULT,
    // IAudioClient3 (18..20)
    pub GetSharedModeEnginePeriod: extern "win64" fn(
        *mut IAudioClient,
        *const WaveFormatEx,
        *mut u32,
        *mut u32,
        *mut u32,
        *mut u32,
    ) -> HRESULT,
    pub GetCurrentSharedModeEnginePeriod: extern "win64" fn(
        *mut IAudioClient,
        *mut *mut WaveFormatEx,
        *mut u32,
    ) -> HRESULT,
    pub InitializeSharedAudioStream: extern "win64" fn(
        *mut IAudioClient,
        u32,
        u32,
        *const WaveFormatEx,
        *const Guid,
    ) -> HRESULT,
}

#[repr(C)]
pub struct IAudioClient {
    pub vtable: *const IAudioClient3Vtbl,
    ref_count: AtomicU32,
    core: Arc<AudioClientCore>,
}

static AUDIO_CLIENT_VTBL: IAudioClient3Vtbl = IAudioClient3Vtbl {
    QueryInterface: client_query_interface,
    AddRef: client_add_ref,
    Release: client_release,
    Initialize: client_initialize,
    GetBufferSize: client_get_buffer_size,
    GetStreamLatency: client_get_stream_latency,
    GetCurrentPadding: client_get_current_padding,
    IsFormatSupported: client_is_format_supported,
    GetMixFormat: client_get_mix_format,
    GetDevicePeriod: client_get_device_period,
    Start: client_start,
    Stop: client_stop,
    Reset: client_reset,
    SetEventHandle: client_set_event_handle,
    GetService: client_get_service,
    IsOffloadCapable: client_is_offload_capable,
    SetClientProperties: client_set_client_properties,
    GetBufferSizeLimits: client_get_buffer_size_limits,
    GetSharedModeEnginePeriod: client_get_shared_mode_engine_period,
    GetCurrentSharedModeEnginePeriod: client_get_current_shared_mode_engine_period,
    InitializeSharedAudioStream: client_initialize_shared_audio_stream,
};

fn new_audio_client(forced_backend: Option<SinkBackend>) -> *mut IAudioClient {
    let client = Box::new(IAudioClient {
        vtable: &AUDIO_CLIENT_VTBL,
        ref_count: AtomicU32::new(1),
        core: Arc::new(AudioClientCore {
            forced_backend,
            stream: Mutex::new(None),
        }),
    });
    Box::into_raw(client)
}

extern "win64" fn client_query_interface(
    this: *mut IAudioClient,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = ptr::null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == IID_IUNKNOWN
        || iid == IID_IAUDIO_CLIENT
        || iid == IID_IAUDIO_CLIENT2
        || iid == IID_IAUDIO_CLIENT3
    {
        client_add_ref(this);
        unsafe { *ppv = this.cast() };
        S_OK
    } else {
        refused("IAudioClient::QueryInterface", &iid);
        E_NOINTERFACE
    }
}

extern "win64" fn client_add_ref(this: *mut IAudioClient) -> u32 {
    unsafe { (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "win64" fn client_release(this: *mut IAudioClient) -> u32 {
    let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this) });
        0
    } else {
        prev - 1
    }
}

extern "win64" fn client_initialize(
    this: *mut IAudioClient,
    share_mode: u32,
    stream_flags: u32,
    hns_buffer_duration: i64,
    hns_periodicity: i64,
    p_format: *const WaveFormatEx,
    audio_session_guid: *const Guid,
) -> HRESULT {
    initialize_with_source(
        this,
        share_mode,
        stream_flags,
        hns_buffer_duration,
        hns_periodicity,
        p_format,
        audio_session_guid,
        "wasapi",
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn initialize_with_source(
    this: *mut IAudioClient,
    share_mode: u32,
    stream_flags: u32,
    hns_buffer_duration: i64,
    hns_periodicity: i64,
    p_format: *const WaveFormatEx,
    _audio_session_guid: *const Guid,
    source: &'static str,
) -> HRESULT {
    if share_mode != AUDCLNT_SHAREMODE_SHARED && share_mode != AUDCLNT_SHAREMODE_EXCLUSIVE {
        return E_INVALIDARG;
    }
    let format = match parse_wave_format(p_format) {
        Ok(f) => f,
        Err(hr) => {
            super::census::wasapi_refused();
            return hr;
        }
    };

    let core = unsafe { &(*this).core };
    let mut guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        return AUDCLNT_E_ALREADY_INITIALIZED;
    }

    let default_period = hns_to_frames(DEFAULT_DEVICE_PERIOD_HNS, format.sample_rate).max(64);
    let min_period = hns_to_frames(MIN_DEVICE_PERIOD_HNS, format.sample_rate).max(32);
    let period_frames = if hns_periodicity > 0 {
        hns_to_frames(hns_periodicity, format.sample_rate).max(min_period)
    } else {
        default_period
    };
    let requested_buffer = if hns_buffer_duration > 0 {
        hns_to_frames(hns_buffer_duration, format.sample_rate)
    } else {
        period_frames.saturating_mul(4)
    };
    let buffer_frames = requested_buffer.max(period_frames.saturating_mul(2));

    let spec = AudioSpec {
        sample_rate: format.sample_rate,
        channels: format.channels,
        channel_mask: format.channel_mask,
        format: format.encoding.sink_format(),
        period_frames,
        buffer_frames,
        reserve_frames: super::sink::reserve_frames(format.sample_rate) as u32,
    };

    let sink = match core.forced_backend {
        Some(kind) => AudioSink::open_with_backend_for(spec, kind, source),
        None => AudioSink::open_for(spec, source),
    };
    let sink = match sink {
        Ok(s) => s,
        Err(err) => {
            tracing::error!(
                source = %source,
                callers = %super::sink::sink_callers(),
                "wasapi: failed to open audio sink: {err}"
            );
            return E_FAIL;
        }
    };

    let encoding = match format.encoding {
        ClientSampleEncoding::F32 => 1,
        ClientSampleEncoding::I16 => 2,
        ClientSampleEncoding::I24 => 3,
        ClientSampleEncoding::I32 => 4,
    };
    super::census::wasapi_open(super::census::wasapi_format(
        encoding,
        format.channels,
        format.sample_rate,
        share_mode == AUDCLNT_SHAREMODE_EXCLUSIVE,
    ));
    let event_callback = (stream_flags & AUDCLNT_STREAMFLAGS_EVENTCALLBACK) != 0;
    *guard = Some(ActiveStream {
        sink,
        format,
        event_callback,
        event_handle: None,
        staging: Vec::new(),
        pending_frames: 0,
    });
    S_OK
}

extern "win64" fn client_get_buffer_size(
    this: *mut IAudioClient,
    p_num_buffer_frames: *mut u32,
) -> HRESULT {
    if p_num_buffer_frames.is_null() {
        return E_POINTER;
    }
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    unsafe { *p_num_buffer_frames = stream.sink.spec().buffer_frames };
    S_OK
}

extern "win64" fn client_get_stream_latency(
    this: *mut IAudioClient,
    phns_latency: *mut i64,
) -> HRESULT {
    if phns_latency.is_null() {
        return E_POINTER;
    }
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    let spec = stream.sink.spec();
    unsafe { *phns_latency = frames_to_hns(spec.period_frames, spec.sample_rate) };
    S_OK
}

extern "win64" fn client_get_current_padding(
    this: *mut IAudioClient,
    p_num_padding_frames: *mut u32,
) -> HRESULT {
    if p_num_padding_frames.is_null() {
        return E_POINTER;
    }
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    unsafe { *p_num_padding_frames = stream.sink.padding_frames() };
    S_OK
}

extern "win64" fn client_is_format_supported(
    _this: *mut IAudioClient,
    share_mode: u32,
    p_format: *const WaveFormatEx,
    pp_closest_match: *mut *mut WaveFormatEx,
) -> HRESULT {
    if !pp_closest_match.is_null() {
        unsafe { *pp_closest_match = ptr::null_mut() };
    }
    if share_mode != AUDCLNT_SHAREMODE_SHARED && share_mode != AUDCLNT_SHAREMODE_EXCLUSIVE {
        return E_INVALIDARG;
    }
    if p_format.is_null() {
        return E_POINTER;
    }
    if share_mode == AUDCLNT_SHAREMODE_SHARED && pp_closest_match.is_null() {
        return E_POINTER;
    }
    match parse_wave_format(p_format) {
        Ok(_) => S_OK,
        Err(_) if share_mode == AUDCLNT_SHAREMODE_SHARED => {
            let closest = alloc_mix_format();
            if closest.is_null() {
                return E_OUTOFMEMORY;
            }
            unsafe { *pp_closest_match = closest };
            S_FALSE
        }
        Err(hr) => hr,
    }
}

extern "win64" fn client_get_mix_format(
    _this: *mut IAudioClient,
    pp_device_format: *mut *mut WaveFormatEx,
) -> HRESULT {
    if pp_device_format.is_null() {
        return E_POINTER;
    }
    let fmt = alloc_mix_format();
    if fmt.is_null() {
        return E_OUTOFMEMORY;
    }
    unsafe { *pp_device_format = fmt };
    S_OK
}

extern "win64" fn client_get_device_period(
    _this: *mut IAudioClient,
    phns_default_device_period: *mut i64,
    phns_minimum_device_period: *mut i64,
) -> HRESULT {
    if phns_default_device_period.is_null() && phns_minimum_device_period.is_null() {
        return E_POINTER;
    }
    if !phns_default_device_period.is_null() {
        unsafe { *phns_default_device_period = DEFAULT_DEVICE_PERIOD_HNS };
    }
    if !phns_minimum_device_period.is_null() {
        unsafe { *phns_minimum_device_period = MIN_DEVICE_PERIOD_HNS };
    }
    S_OK
}

extern "win64" fn client_start(this: *mut IAudioClient) -> HRESULT {
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    if stream.sink.is_running() {
        return AUDCLNT_E_NOT_STOPPED;
    }
    if stream.event_callback && stream.event_handle.is_none() {
        return AUDCLNT_E_EVENTHANDLE_NOT_SET;
    }
    stream.sink.start();
    S_OK
}

extern "win64" fn client_stop(this: *mut IAudioClient) -> HRESULT {
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    stream.sink.stop();
    S_OK
}

extern "win64" fn client_reset(this: *mut IAudioClient) -> HRESULT {
    let core = unsafe { &(*this).core };
    let mut guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_mut() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    if stream.sink.is_running() {
        return AUDCLNT_E_NOT_STOPPED;
    }
    stream.pending_frames = 0;
    stream.sink.reset();
    S_OK
}

extern "win64" fn client_set_event_handle(
    this: *mut IAudioClient,
    event_handle: *mut c_void,
) -> HRESULT {
    if event_handle.is_null() {
        return E_INVALIDARG;
    }
    let core = unsafe { &(*this).core };
    let mut guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_mut() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    if !stream.event_callback {
        return AUDCLNT_E_EVENTHANDLE_NOT_EXPECTED;
    }
    let raw_handle = event_handle as usize;
    stream.event_handle = Some(raw_handle);
    stream.sink.set_period_callback(Some(Arc::new(move || {
        let _ = pengvin_win32::sync::SetEvent(raw_handle as *mut c_void);
    })));
    S_OK
}

extern "win64" fn client_get_service(
    this: *mut IAudioClient,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = ptr::null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let core = unsafe { &(*this).core };
    {
        let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            return AUDCLNT_E_NOT_INITIALIZED;
        }
    }
    let iid = unsafe { *riid };
    if iid == IID_IAUDIO_RENDER_CLIENT {
        let obj = Box::new(IAudioRenderClient {
            vtable: &RENDER_CLIENT_VTBL,
            ref_count: AtomicU32::new(1),
            core: Arc::clone(core),
        });
        unsafe { *ppv = Box::into_raw(obj).cast() };
        S_OK
    } else if iid == IID_IAUDIO_CLOCK || iid == IID_IAUDIO_CLOCK2 {
        let obj = Box::new(IAudioClock {
            vtable: &AUDIO_CLOCK_VTBL,
            ref_count: AtomicU32::new(1),
            core: Arc::clone(core),
        });
        unsafe { *ppv = Box::into_raw(obj).cast() };
        S_OK
    } else if iid == IID_ISIMPLE_AUDIO_VOLUME {
        let obj = Box::new(ISimpleAudioVolume {
            vtable: &SIMPLE_VOLUME_VTBL,
            ref_count: AtomicU32::new(1),
            core: Arc::clone(core),
        });
        unsafe { *ppv = Box::into_raw(obj).cast() };
        S_OK
    } else {
        refused("IAudioClient::GetService", &iid);
        E_NOINTERFACE
    }
}

extern "win64" fn client_is_offload_capable(
    _this: *mut IAudioClient,
    _category: u32,
    pb_offload_capable: *mut i32,
) -> HRESULT {
    if pb_offload_capable.is_null() {
        return E_POINTER;
    }
    unsafe { *pb_offload_capable = 0 };
    S_OK
}

extern "win64" fn client_set_client_properties(
    _this: *mut IAudioClient,
    p_properties: *const c_void,
) -> HRESULT {
    if p_properties.is_null() {
        return E_POINTER;
    }
    S_OK
}

extern "win64" fn client_get_buffer_size_limits(
    _this: *mut IAudioClient,
    p_format: *const WaveFormatEx,
    _b_event_driven: i32,
    phns_min: *mut i64,
    phns_max: *mut i64,
) -> HRESULT {
    if phns_min.is_null() || phns_max.is_null() {
        return E_POINTER;
    }
    if let Err(hr) = parse_wave_format(p_format) {
        return hr;
    }
    unsafe {
        *phns_min = MIN_DEVICE_PERIOD_HNS;
        *phns_max = MAX_BUFFER_DURATION_HNS;
    }
    S_OK
}

extern "win64" fn client_get_shared_mode_engine_period(
    _this: *mut IAudioClient,
    p_format: *const WaveFormatEx,
    p_default: *mut u32,
    p_fundamental: *mut u32,
    p_min: *mut u32,
    p_max: *mut u32,
) -> HRESULT {
    if p_default.is_null() || p_fundamental.is_null() || p_min.is_null() || p_max.is_null() {
        return E_POINTER;
    }
    let fmt = match parse_wave_format(p_format) {
        Ok(f) => f,
        Err(hr) => return hr,
    };
    let default_frames = hns_to_frames(DEFAULT_DEVICE_PERIOD_HNS, fmt.sample_rate).max(64);
    let min_frames = hns_to_frames(MIN_DEVICE_PERIOD_HNS, fmt.sample_rate).max(32);
    let max_frames = hns_to_frames(MAX_BUFFER_DURATION_HNS, fmt.sample_rate);
    unsafe {
        *p_default = default_frames;
        *p_fundamental = min_frames;
        *p_min = min_frames;
        *p_max = max_frames;
    }
    S_OK
}

extern "win64" fn client_get_current_shared_mode_engine_period(
    this: *mut IAudioClient,
    pp_format: *mut *mut WaveFormatEx,
    p_current_period_in_frames: *mut u32,
) -> HRESULT {
    if pp_format.is_null() || p_current_period_in_frames.is_null() {
        return E_POINTER;
    }
    let fmt = alloc_mix_format();
    if fmt.is_null() {
        return E_OUTOFMEMORY;
    }
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let period = guard.as_ref().map_or_else(
        || hns_to_frames(DEFAULT_DEVICE_PERIOD_HNS, DEFAULT_SAMPLE_RATE),
        |s| s.sink.spec().period_frames,
    );
    unsafe {
        *pp_format = fmt;
        *p_current_period_in_frames = period;
    }
    S_OK
}

extern "win64" fn client_initialize_shared_audio_stream(
    this: *mut IAudioClient,
    stream_flags: u32,
    period_in_frames: u32,
    p_format: *const WaveFormatEx,
    audio_session_guid: *const Guid,
) -> HRESULT {
    let fmt = match parse_wave_format(p_format) {
        Ok(f) => f,
        Err(hr) => {
            super::census::wasapi_refused();
            return hr;
        }
    };
    let hns_period = if period_in_frames > 0 {
        frames_to_hns(period_in_frames, fmt.sample_rate)
    } else {
        DEFAULT_DEVICE_PERIOD_HNS
    };
    let hns_buffer = hns_period.saturating_mul(2);
    initialize_with_source(
        this,
        AUDCLNT_SHAREMODE_SHARED,
        stream_flags,
        hns_buffer,
        hns_period,
        p_format,
        audio_session_guid,
        "wasapi-shared",
    )
}

#[repr(C)]
pub struct IAudioRenderClientVtbl {
    pub QueryInterface: extern "win64" fn(*mut IAudioRenderClient, *const Guid, *mut *mut c_void) -> HRESULT,
    pub AddRef: extern "win64" fn(*mut IAudioRenderClient) -> u32,
    pub Release: extern "win64" fn(*mut IAudioRenderClient) -> u32,
    pub GetBuffer: extern "win64" fn(*mut IAudioRenderClient, u32, *mut *mut u8) -> HRESULT,
    pub ReleaseBuffer: extern "win64" fn(*mut IAudioRenderClient, u32, u32) -> HRESULT,
}

#[repr(C)]
pub struct IAudioRenderClient {
    pub vtable: *const IAudioRenderClientVtbl,
    ref_count: AtomicU32,
    core: Arc<AudioClientCore>,
}

static RENDER_CLIENT_VTBL: IAudioRenderClientVtbl = IAudioRenderClientVtbl {
    QueryInterface: render_query_interface,
    AddRef: render_add_ref,
    Release: render_release,
    GetBuffer: render_get_buffer,
    ReleaseBuffer: render_release_buffer,
};

extern "win64" fn render_query_interface(
    this: *mut IAudioRenderClient,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = ptr::null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == IID_IUNKNOWN || iid == IID_IAUDIO_RENDER_CLIENT {
        render_add_ref(this);
        unsafe { *ppv = this.cast() };
        S_OK
    } else {
        refused("IAudioRenderClient::QueryInterface", &iid);
        E_NOINTERFACE
    }
}

extern "win64" fn render_add_ref(this: *mut IAudioRenderClient) -> u32 {
    unsafe { (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "win64" fn render_release(this: *mut IAudioRenderClient) -> u32 {
    let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this) });
        0
    } else {
        prev - 1
    }
}

/// Nice value for the thread that answers `GetBuffer` (the title's audio pump) while the native
/// PipeWire stream is active. Its answers are the producer's timing, so it runs ahead of the game.
const PUMP_NICE: i32 = -10;

thread_local! {
    static PUMP_NICE_SET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn pump_priority() {
    if !super::sink::pw_native::native_active() {
        return;
    }
    PUMP_NICE_SET.with(|set| {
        if set.get() {
            return;
        }
        set.set(true);
        let tid = pengvin_linux::sys::tid();
        // Above the game's other threads, so a busy frame (20 fps and under) does not leave the
        // device short. Most sessions may not raise a nice value themselves (`RLIMIT_NICE`):
        // RealtimeKit is asked then, from a thread of its own, since the system bus can take up to
        // a second to answer and the pump is the title's audio timing; rtkit takes the pump's tid.
        if let Err(error) = pengvin_linux::sys::set_priority(tid, PUMP_NICE) {
            let ask = move || match super::rtkit::make_thread_high_priority(tid, PUMP_NICE) {
                Ok(()) => tracing::info!(nice = PUMP_NICE, tid, "audio pump: priority raised through RealtimeKit"),
                Err(rtkit) => tracing::warn!(
                    nice = PUMP_NICE,
                    %error,
                    %rtkit,
                    "audio pump: could not raise its priority, itself or through RealtimeKit"
                ),
            };
            if let Err(spawn) = std::thread::Builder::new().name("pengvin-rtkit".into()).spawn(ask) {
                tracing::warn!(nice = PUMP_NICE, %spawn, "audio pump: could not ask RealtimeKit for its priority");
            }
        }
        pengvin_win32::time::mark_pump_thread();
    });
}

extern "win64" fn render_get_buffer(
    this: *mut IAudioRenderClient,
    num_frames_requested: u32,
    pp_data: *mut *mut u8,
) -> HRESULT {
    pump_priority();
    if pp_data.is_null() {
        return E_POINTER;
    }
    unsafe { *pp_data = ptr::null_mut() };

    let core = unsafe { &(*this).core };
    let mut guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_mut() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    if stream.pending_frames != 0 {
        return AUDCLNT_E_OUT_OF_ORDER;
    }
    if num_frames_requested == 0 {
        return S_OK;
    }
    let available = stream.sink.available_write_frames();
    if num_frames_requested > available {
        return AUDCLNT_E_BUFFER_TOO_LARGE;
    }

    let bytes = num_frames_requested as usize * stream.format.block_align;
    stream.staging.resize(bytes, 0);
    stream.staging[..bytes].fill(0);
    stream.pending_frames = num_frames_requested;
    unsafe { *pp_data = stream.staging.as_mut_ptr() };
    S_OK
}

extern "win64" fn render_release_buffer(
    this: *mut IAudioRenderClient,
    num_frames_written: u32,
    dw_flags: u32,
) -> HRESULT {
    let core = unsafe { &(*this).core };
    let mut guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_mut() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    if num_frames_written == 0 {
        stream.pending_frames = 0;
        return S_OK;
    }
    if stream.pending_frames == 0 {
        return AUDCLNT_E_OUT_OF_ORDER;
    }
    if num_frames_written > stream.pending_frames {
        return AUDCLNT_E_INVALID_SIZE;
    }

    let frames = num_frames_written as usize;
    let channels = usize::from(stream.format.channels);
    let sample_count = frames * channels;
    let silent = (dw_flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0;

    if silent {
        let zeroes = vec![0.0_f32; sample_count];
        let _ = stream.sink.write_f32(&zeroes);
    } else {
        let bytes = frames * stream.format.block_align;
        let raw = &stream.staging[..bytes];
        match stream.format.encoding {
            ClientSampleEncoding::F32 => {
                let mut f32_buf = Vec::with_capacity(sample_count);
                for chunk in raw.as_chunks::<4>().0 {
                    f32_buf.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
                }
                let _ = stream.sink.write_f32(&f32_buf);
            }
            ClientSampleEncoding::I16 => {
                let mut i16_buf = Vec::with_capacity(sample_count);
                for chunk in raw.as_chunks::<2>().0 {
                    i16_buf.push(i16::from_le_bytes([chunk[0], chunk[1]]));
                }
                let _ = stream.sink.write_i16(&i16_buf);
            }
            ClientSampleEncoding::I24 => {
                let mut f32_buf = Vec::with_capacity(sample_count);
                for chunk in raw.as_chunks::<3>().0 {
                    let sign = if (chunk[2] & 0x80) != 0 { 0xFF } else { 0x00 };
                    let val = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], sign]);
                    f32_buf.push((val as f32 / 8_388_608.0_f32).clamp(-1.0, 1.0));
                }
                let _ = stream.sink.write_f32(&f32_buf);
            }
            ClientSampleEncoding::I32 => {
                let mut f32_buf = Vec::with_capacity(sample_count);
                for chunk in raw.as_chunks::<4>().0 {
                    let val = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    f32_buf.push((val as f64 / 2_147_483_648.0_f64).clamp(-1.0, 1.0) as f32);
                }
                let _ = stream.sink.write_f32(&f32_buf);
            }
        }
    }

    stream.pending_frames = 0;
    S_OK
}

#[repr(C)]
pub struct IAudioClockVtbl {
    pub QueryInterface: extern "win64" fn(*mut IAudioClock, *const Guid, *mut *mut c_void) -> HRESULT,
    pub AddRef: extern "win64" fn(*mut IAudioClock) -> u32,
    pub Release: extern "win64" fn(*mut IAudioClock) -> u32,
    pub GetFrequency: extern "win64" fn(*mut IAudioClock, *mut u64) -> HRESULT,
    pub GetPosition: extern "win64" fn(*mut IAudioClock, *mut u64, *mut u64) -> HRESULT,
    pub GetCharacteristics: extern "win64" fn(*mut IAudioClock, *mut u32) -> HRESULT,
}

#[repr(C)]
pub struct IAudioClock {
    pub vtable: *const IAudioClockVtbl,
    ref_count: AtomicU32,
    core: Arc<AudioClientCore>,
}

static AUDIO_CLOCK_VTBL: IAudioClockVtbl = IAudioClockVtbl {
    QueryInterface: clock_query_interface,
    AddRef: clock_add_ref,
    Release: clock_release,
    GetFrequency: clock_get_frequency,
    GetPosition: clock_get_position,
    GetCharacteristics: clock_get_characteristics,
};

extern "win64" fn clock_query_interface(
    this: *mut IAudioClock,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = ptr::null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == IID_IUNKNOWN || iid == IID_IAUDIO_CLOCK || iid == IID_IAUDIO_CLOCK2 {
        clock_add_ref(this);
        unsafe { *ppv = this.cast() };
        S_OK
    } else {
        refused("IAudioClock::QueryInterface", &iid);
        E_NOINTERFACE
    }
}

extern "win64" fn clock_add_ref(this: *mut IAudioClock) -> u32 {
    unsafe { (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "win64" fn clock_release(this: *mut IAudioClock) -> u32 {
    let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this) });
        0
    } else {
        prev - 1
    }
}

extern "win64" fn clock_get_frequency(this: *mut IAudioClock, pu64_frequency: *mut u64) -> HRESULT {
    if pu64_frequency.is_null() {
        return E_POINTER;
    }
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    unsafe { *pu64_frequency = u64::from(stream.sink.spec().sample_rate) };
    S_OK
}

extern "win64" fn clock_get_position(
    this: *mut IAudioClock,
    pu64_position: *mut u64,
    pu64_qpc_position: *mut u64,
) -> HRESULT {
    if pu64_position.is_null() {
        return E_POINTER;
    }
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    unsafe { *pu64_position = stream.sink.stats().frames_played };
    if !pu64_qpc_position.is_null() {
        unsafe { *pu64_qpc_position = monotonic_qpc_100ns() };
    }
    S_OK
}

extern "win64" fn clock_get_characteristics(
    _this: *mut IAudioClock,
    pdw_characteristics: *mut u32,
) -> HRESULT {
    if pdw_characteristics.is_null() {
        return E_POINTER;
    }
    unsafe { *pdw_characteristics = AUDIOCLOCK_CHARACTERISTIC_FIXED_FREQ };
    S_OK
}

#[repr(C)]
pub struct ISimpleAudioVolumeVtbl {
    pub QueryInterface: extern "win64" fn(*mut ISimpleAudioVolume, *const Guid, *mut *mut c_void) -> HRESULT,
    pub AddRef: extern "win64" fn(*mut ISimpleAudioVolume) -> u32,
    pub Release: extern "win64" fn(*mut ISimpleAudioVolume) -> u32,
    pub SetMasterVolume: extern "win64" fn(*mut ISimpleAudioVolume, f32, *const Guid) -> HRESULT,
    pub GetMasterVolume: extern "win64" fn(*mut ISimpleAudioVolume, *mut f32) -> HRESULT,
    pub SetMute: extern "win64" fn(*mut ISimpleAudioVolume, i32, *const Guid) -> HRESULT,
    pub GetMute: extern "win64" fn(*mut ISimpleAudioVolume, *mut i32) -> HRESULT,
}

#[repr(C)]
pub struct ISimpleAudioVolume {
    pub vtable: *const ISimpleAudioVolumeVtbl,
    ref_count: AtomicU32,
    core: Arc<AudioClientCore>,
}

static SIMPLE_VOLUME_VTBL: ISimpleAudioVolumeVtbl = ISimpleAudioVolumeVtbl {
    QueryInterface: volume_query_interface,
    AddRef: volume_add_ref,
    Release: volume_release,
    SetMasterVolume: volume_set_master,
    GetMasterVolume: volume_get_master,
    SetMute: volume_set_mute,
    GetMute: volume_get_mute,
};

extern "win64" fn volume_query_interface(
    this: *mut ISimpleAudioVolume,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = ptr::null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == IID_IUNKNOWN || iid == IID_ISIMPLE_AUDIO_VOLUME {
        volume_add_ref(this);
        unsafe { *ppv = this.cast() };
        S_OK
    } else {
        refused("ISimpleAudioVolume::QueryInterface", &iid);
        E_NOINTERFACE
    }
}

extern "win64" fn volume_add_ref(this: *mut ISimpleAudioVolume) -> u32 {
    unsafe { (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "win64" fn volume_release(this: *mut ISimpleAudioVolume) -> u32 {
    let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this) });
        0
    } else {
        prev - 1
    }
}

extern "win64" fn volume_set_master(
    this: *mut ISimpleAudioVolume,
    f_level: f32,
    _event_context: *const Guid,
) -> HRESULT {
    if !f_level.is_finite() || !(0.0..=1.0).contains(&f_level) {
        return E_INVALIDARG;
    }
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    stream.sink.set_volume(f_level);
    S_OK
}

extern "win64" fn volume_get_master(
    this: *mut ISimpleAudioVolume,
    pf_level: *mut f32,
) -> HRESULT {
    if pf_level.is_null() {
        return E_POINTER;
    }
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    unsafe { *pf_level = stream.sink.volume() };
    S_OK
}

extern "win64" fn volume_set_mute(
    this: *mut ISimpleAudioVolume,
    b_mute: i32,
    _event_context: *const Guid,
) -> HRESULT {
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    stream.sink.set_muted(b_mute != 0);
    S_OK
}

extern "win64" fn volume_get_mute(this: *mut ISimpleAudioVolume, pb_mute: *mut i32) -> HRESULT {
    if pb_mute.is_null() {
        return E_POINTER;
    }
    let core = unsafe { &(*this).core };
    let guard = core.stream.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return AUDCLNT_E_NOT_INITIALIZED;
    };
    unsafe { *pb_mute = i32::from(stream.sink.is_muted()) };
    S_OK
}

#[repr(C)]
pub struct IActivateAudioInterfaceAsyncOperationVtbl {
    pub QueryInterface: extern "win64" fn(*mut IActivateAudioInterfaceAsyncOperation, *const Guid, *mut *mut c_void) -> HRESULT,
    pub AddRef: extern "win64" fn(*mut IActivateAudioInterfaceAsyncOperation) -> u32,
    pub Release: extern "win64" fn(*mut IActivateAudioInterfaceAsyncOperation) -> u32,
    pub GetActivateResult: extern "win64" fn(
        *mut IActivateAudioInterfaceAsyncOperation,
        *mut HRESULT,
        *mut *mut c_void,
    ) -> HRESULT,
}

#[repr(C)]
pub struct IActivateAudioInterfaceAsyncOperation {
    pub vtable: *const IActivateAudioInterfaceAsyncOperationVtbl,
    ref_count: AtomicU32,
    result_hr: HRESULT,
    activated: Mutex<*mut c_void>,
}

static ACTIVATE_OP_VTBL: IActivateAudioInterfaceAsyncOperationVtbl =
    IActivateAudioInterfaceAsyncOperationVtbl {
        QueryInterface: activate_op_query_interface,
        AddRef: activate_op_add_ref,
        Release: activate_op_release,
        GetActivateResult: activate_op_get_result,
    };

extern "win64" fn activate_op_query_interface(
    this: *mut IActivateAudioInterfaceAsyncOperation,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = ptr::null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == IID_IUNKNOWN || iid == IID_IACTIVATE_AUDIO_INTERFACE_ASYNC_OPERATION {
        activate_op_add_ref(this);
        unsafe { *ppv = this.cast() };
        S_OK
    } else {
        refused(
            "IActivateAudioInterfaceAsyncOperation::QueryInterface",
            &iid,
        );
        E_NOINTERFACE
    }
}

extern "win64" fn activate_op_add_ref(this: *mut IActivateAudioInterfaceAsyncOperation) -> u32 {
    unsafe { (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "win64" fn activate_op_release(this: *mut IActivateAudioInterfaceAsyncOperation) -> u32 {
    let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::AcqRel) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        let op = unsafe { Box::from_raw(this) };
        let ptr = *op.activated.lock().unwrap_or_else(|e| e.into_inner());
        if !ptr.is_null() {
            com_release(ptr);
        }
        0
    } else {
        prev - 1
    }
}

extern "win64" fn activate_op_get_result(
    this: *mut IActivateAudioInterfaceAsyncOperation,
    activate_result: *mut HRESULT,
    activated_interface: *mut *mut c_void,
) -> HRESULT {
    if activate_result.is_null() || activated_interface.is_null() {
        return E_POINTER;
    }
    let op = unsafe { &*this };
    let client = *op.activated.lock().unwrap_or_else(|e| e.into_inner());
    unsafe { *activate_result = op.result_hr };
    if !client.is_null() {
        com_add_ref(client);
        unsafe { *activated_interface = client };
    } else {
        unsafe { *activated_interface = ptr::null_mut() };
    }
    S_OK
}

#[repr(C)]
struct IActivateAudioInterfaceCompletionHandlerVtbl {
    _query_interface: usize,
    _add_ref: usize,
    _release: usize,
    activate_completed: extern "win64" fn(*mut c_void, *mut IActivateAudioInterfaceAsyncOperation) -> HRESULT,
}

#[repr(C)]
struct IActivateAudioInterfaceCompletionHandler {
    vtable: *const IActivateAudioInterfaceCompletionHandlerVtbl,
}

/// # Safety
///
/// `riid` is null or a readable `Guid`; `completion_handler` is null or a live
/// `IActivateAudioInterfaceCompletionHandler`; `activation_operation` is null or valid to write
/// a pointer.
unsafe fn activate_audio_interface_async_impl(
    forced_backend: Option<SinkBackend>,
    _device_interface_path: *const u16,
    riid: *const Guid,
    _activation_params: *mut c_void,
    completion_handler: *mut c_void,
    activation_operation: *mut *mut c_void,
) -> HRESULT {
    if !activation_operation.is_null() {
        unsafe { *activation_operation = ptr::null_mut() };
    }
    if riid.is_null() || completion_handler.is_null() || activation_operation.is_null() {
        return E_POINTER;
    }
    let requested = unsafe { *riid };
    let (result_hr, client) = match activated(requested, forced_backend) {
        Some(interface) => (S_OK, interface),
        None => {
            refused("ActivateAudioInterfaceAsync", &requested);
            (E_NOINTERFACE, ptr::null_mut())
        }
    };

    let op = Box::into_raw(Box::new(IActivateAudioInterfaceAsyncOperation {
        vtable: &ACTIVATE_OP_VTBL,
        ref_count: AtomicU32::new(1),
        result_hr,
        activated: Mutex::new(client),
    }));

    unsafe { *activation_operation = op.cast() };

    let handler = completion_handler.cast::<IActivateAudioInterfaceCompletionHandler>();
    // SAFETY: valid COM completion handler with `ActivateCompleted` at slot 3.
    let vtbl = unsafe { (*handler).vtable };
    if !vtbl.is_null() {
        let _ = unsafe { ((*vtbl).activate_completed)(completion_handler, op) };
    }
    S_OK
}

/// # Safety
///
/// `riid` is null or a readable `Guid`; `completion_handler` is null or a live
/// `IActivateAudioInterfaceCompletionHandler`; `activation_operation` is null or valid to write
/// a pointer.
pub unsafe extern "win64" fn activate_audio_interface_async(
    device_interface_path: *const u16,
    riid: *const Guid,
    activation_params: *mut c_void,
    completion_handler: *mut c_void,
    activation_operation: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: the caller's pointers, passed on unchanged.
    unsafe {
        activate_audio_interface_async_impl(
            None,
            device_interface_path,
            riid,
            activation_params,
            completion_handler,
            activation_operation,
        )
    }
}

/// # Safety
///
/// `riid` is null or a readable `Guid`; `ppv` is null or valid to write a pointer.
pub unsafe fn create_mm_device_enumerator_with_backend(
    forced_backend: Option<SinkBackend>,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = ptr::null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid != IID_IUNKNOWN && iid != IID_IMMDEVICE_ENUMERATOR {
        refused("CoCreateInstance(MMDeviceEnumerator)", &iid);
        return E_NOINTERFACE;
    }
    let enumerator = Box::new(IMMDeviceEnumerator {
        vtable: &DEVICE_ENUMERATOR_VTBL,
        ref_count: AtomicU32::new(1),
        forced_backend,
    });
    unsafe { *ppv = Box::into_raw(enumerator).cast() };
    S_OK
}

/// # Safety
///
/// `rclsid` and `riid` are each null or a readable `Guid`; `ppv` is null or valid to write a
/// pointer.
pub unsafe extern "win64" fn create_mm_device_enumerator(
    rclsid: *const Guid,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() {
        return E_POINTER;
    }
    if unsafe { *rclsid } != CLSID_MMDEVICE_ENUMERATOR {
        return E_NOTIMPL;
    }
    // SAFETY: the caller's pointers, passed on unchanged.
    unsafe { create_mm_device_enumerator_with_backend(None, riid, ppv) }
}

pub fn register() {
    unsafe {
        register_class_factory(CLSID_MMDEVICE_ENUMERATOR, create_mm_device_enumerator);
        register_activate_audio_interface_async(activate_audio_interface_async);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn create_null_enumerator() -> *mut IMMDeviceEnumerator {
        let mut raw = ptr::null_mut();
        // SAFETY: static ids, a local out slot and, where taken, a live local handler.
        assert_eq!(
            unsafe {
                create_mm_device_enumerator_with_backend(
                    Some(SinkBackend::Null),
                    &IID_IMMDEVICE_ENUMERATOR,
                    &mut raw
                )
            },
            S_OK
        );
        assert!(!raw.is_null());
        raw.cast()
    }

    fn activate_null_client() -> (*mut IMMDeviceEnumerator, *mut IMMDevice, *mut IAudioClient) {
        let enumerator = create_null_enumerator();
        let mut dev_raw = ptr::null_mut();
        unsafe {
            assert_eq!(
                ((*(*enumerator).vtable).GetDefaultAudioEndpoint)(
                    enumerator,
                    E_RENDER,
                    0,
                    &mut dev_raw
                ),
                S_OK
            );
        }
        let dev = dev_raw.cast::<IMMDevice>();
        let mut client_raw = ptr::null_mut();
        unsafe {
            assert_eq!(
                ((*(*dev).vtable).Activate)(
                    dev,
                    &IID_IAUDIO_CLIENT,
                    0x17,
                    ptr::null_mut(),
                    &mut client_raw
                ),
                S_OK
            );
        }
        (enumerator, dev, client_raw.cast())
    }

    #[test]
    fn windows_audio_struct_abi_sizes() {
        assert_eq!(std::mem::size_of::<Guid>(), 16);
        assert_eq!(std::mem::size_of::<WaveFormatEx>(), 18);
        assert_eq!(std::mem::size_of::<WaveFormatExtensible>(), 40);
        assert_eq!(std::mem::size_of::<PropertyKey>(), 20);
        assert_eq!(std::mem::size_of::<PropVariant>(), 24);
    }

    #[test]
    fn co_create_instance_dispatches_mm_device_enumerator() {
        register();
        let mut raw = ptr::null_mut();
        // SAFETY: static ids, a local out slot and, where taken, a live local handler.
        assert_eq!(
            unsafe {
                pengvin_win32::com::CoCreateInstance(
                    &CLSID_MMDEVICE_ENUMERATOR,
                    ptr::null_mut(),
                    0x17,
                    &IID_IMMDEVICE_ENUMERATOR,
                    &mut raw,
                )
            },
            S_OK
        );
        assert!(!raw.is_null());
        let enumerator = raw.cast::<IMMDeviceEnumerator>();
        unsafe {
            assert_eq!(((*(*enumerator).vtable).Release)(enumerator), 0);
        }
    }

    #[test]
    fn enumerator_collection_device_and_property_store() {
        let enumerator = create_null_enumerator();
        unsafe {
            let mut col_raw = ptr::null_mut();
            assert_eq!(
                ((*(*enumerator).vtable).EnumAudioEndpoints)(
                    enumerator,
                    E_RENDER,
                    DEVICE_STATE_ACTIVE,
                    &mut col_raw
                ),
                S_OK
            );
            let col = col_raw.cast::<IMMDeviceCollection>();
            let mut count = 0;
            assert_eq!(((*(*col).vtable).GetCount)(col, &mut count), S_OK);
            assert_eq!(count, 1);

            let mut dev_raw = ptr::null_mut();
            assert_eq!(((*(*col).vtable).Item)(col, 1, &mut dev_raw), E_INVALIDARG);
            assert_eq!(((*(*col).vtable).Item)(col, 0, &mut dev_raw), S_OK);
            let dev = dev_raw.cast::<IMMDevice>();

            let mut state = 0;
            assert_eq!(((*(*dev).vtable).GetState)(dev, &mut state), S_OK);
            assert_eq!(state, DEVICE_STATE_ACTIVE);

            let mut id_ptr = ptr::null_mut();
            assert_eq!(((*(*dev).vtable).GetId)(dev, &mut id_ptr), S_OK);
            assert_eq!(read_utf16_lossy(id_ptr), DEFAULT_DEVICE_ID);

            let mut dev2_raw = ptr::null_mut();
            assert_eq!(
                ((*(*enumerator).vtable).GetDevice)(enumerator, id_ptr, &mut dev2_raw),
                S_OK
            );
            assert!(!dev2_raw.is_null());
            let dev2 = dev2_raw.cast::<IMMDevice>();
            assert_eq!(((*(*dev2).vtable).Release)(dev2), 0);
            libc::free(id_ptr.cast());

            let mut ps_raw = ptr::null_mut();
            assert_eq!(
                ((*(*dev).vtable).OpenPropertyStore)(dev, 0, &mut ps_raw),
                S_OK
            );
            let ps = ps_raw.cast::<IPropertyStore>();
            let mut pv = PropVariant {
                vt: 0,
                reserved1: 0,
                reserved2: 0,
                reserved3: 0,
                data0: 0,
                data1: 0,
            };
            assert_eq!(
                ((*(*ps).vtable).GetValue)(ps, &PKEY_DEVICE_FRIENDLY_NAME, &mut pv),
                S_OK
            );
            assert_eq!(pv.vt, VT_LPWSTR);
            let name_ptr = pv.data0 as usize as *mut u16;
            assert_eq!(read_utf16_lossy(name_ptr), DEFAULT_FRIENDLY_NAME);
            libc::free(name_ptr.cast());

            assert_eq!(
                ((*(*ps).vtable).GetValue)(ps, &PKEY_AUDIO_ENGINE_DEVICE_FORMAT, &mut pv),
                S_OK
            );
            assert_eq!(pv.vt, VT_BLOB);
            assert_eq!(pv.data0 as usize, std::mem::size_of::<WaveFormatExtensible>());
            libc::free(pv.data1 as usize as *mut c_void);

            let unknown_key = PropertyKey {
                fmtid: IID_IUNKNOWN,
                pid: 99,
            };
            assert_eq!(((*(*ps).vtable).GetValue)(ps, &unknown_key, &mut pv), S_OK);
            assert_eq!(pv.vt, VT_EMPTY);

            let mut cap_raw = ptr::null_mut();
            assert_eq!(
                ((*(*enumerator).vtable).GetDefaultAudioEndpoint)(
                    enumerator,
                    E_CAPTURE,
                    0,
                    &mut cap_raw
                ),
                E_NOTFOUND
            );

            assert_eq!(((*(*ps).vtable).Release)(ps), 0);
            assert_eq!(((*(*dev).vtable).Release)(dev), 0);
            assert_eq!(((*(*col).vtable).Release)(col), 0);
            assert_eq!(((*(*enumerator).vtable).Release)(enumerator), 0);
        }
    }

    #[test]
    fn event_driven_wasapi_render_loop_with_n04_event_handle() {
        let (enumerator, dev, client) = activate_null_client();
        unsafe {
            let vtbl = &*(*client).vtable;
            let mut mix_ptr = ptr::null_mut();
            assert_eq!((vtbl.GetMixFormat)(client, &mut mix_ptr), S_OK);
            assert!(!mix_ptr.is_null());
            let mix = ptr::read_unaligned(mix_ptr);
            assert_eq!({ mix.nSamplesPerSec }, 48_000);
            assert_eq!({ mix.nChannels }, 2);
            assert_eq!({ mix.wBitsPerSample }, 32);

            let mut closest = ptr::null_mut();
            assert_eq!(
                (vtbl.IsFormatSupported)(
                    client,
                    AUDCLNT_SHAREMODE_SHARED,
                    mix_ptr,
                    &mut closest
                ),
                S_OK
            );
            assert!(closest.is_null());

            assert_eq!(
                (vtbl.Initialize)(
                    client,
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    400_000,
                    100_000,
                    mix_ptr,
                    ptr::null()
                ),
                S_OK
            );
            assert_eq!(
                (vtbl.Initialize)(
                    client,
                    AUDCLNT_SHAREMODE_SHARED,
                    0,
                    400_000,
                    0,
                    mix_ptr,
                    ptr::null()
                ),
                AUDCLNT_E_ALREADY_INITIALIZED
            );
            libc::free(mix_ptr.cast());

            let mut buf_frames = 0;
            assert_eq!((vtbl.GetBufferSize)(client, &mut buf_frames), S_OK);
            assert_eq!(buf_frames, 1920);

            assert_eq!((vtbl.Start)(client), AUDCLNT_E_EVENTHANDLE_NOT_SET);

            let event = pengvin_win32::sync::CreateEventW(ptr::null_mut(), 0, 0, ptr::null());
            assert!(!event.is_null());
            assert_eq!((vtbl.SetEventHandle)(client, event), S_OK);

            let mut render_raw = ptr::null_mut();
            assert_eq!(
                (vtbl.GetService)(client, &IID_IAUDIO_RENDER_CLIENT, &mut render_raw),
                S_OK
            );
            let render = render_raw.cast::<IAudioRenderClient>();

            let mut clock_raw = ptr::null_mut();
            assert_eq!(
                (vtbl.GetService)(client, &IID_IAUDIO_CLOCK, &mut clock_raw),
                S_OK
            );
            let clock = clock_raw.cast::<IAudioClock>();

            let mut vol_raw = ptr::null_mut();
            assert_eq!(
                (vtbl.GetService)(client, &IID_ISIMPLE_AUDIO_VOLUME, &mut vol_raw),
                S_OK
            );
            let vol = vol_raw.cast::<ISimpleAudioVolume>();

            assert_eq!(
                ((*(*vol).vtable).SetMasterVolume)(vol, 1.5, ptr::null()),
                E_INVALIDARG
            );
            assert_eq!(
                ((*(*vol).vtable).SetMasterVolume)(vol, 0.5, ptr::null()),
                S_OK
            );
            let mut level = 0.0;
            assert_eq!(((*(*vol).vtable).GetMasterVolume)(vol, &mut level), S_OK);
            assert!((level - 0.5).abs() < 1e-6);

            assert_eq!((vtbl.Start)(client), S_OK);
            assert_eq!((vtbl.Start)(client), AUDCLNT_E_NOT_STOPPED);

            for period in 0..3 {
                let wait = pengvin_win32::sync::WaitForSingleObject(event, 500);
                assert_eq!(wait, 0, "N04 event should signal on period {period}");

                let mut padding = 0;
                assert_eq!((vtbl.GetCurrentPadding)(client, &mut padding), S_OK);
                let avail = buf_frames - padding;
                let to_write = avail.min(480);
                assert!(to_write > 0);

                let mut data = ptr::null_mut();
                assert_eq!(
                    ((*(*render).vtable).GetBuffer)(render, to_write, &mut data),
                    S_OK
                );
                assert!(!data.is_null());

                let mut data2 = ptr::null_mut();
                assert_eq!(
                    ((*(*render).vtable).GetBuffer)(render, 1, &mut data2),
                    AUDCLNT_E_OUT_OF_ORDER
                );

                if period < 2 {
                    let samples = std::slice::from_raw_parts_mut(
                        data.cast::<f32>(),
                        to_write as usize * 2,
                    );
                    for i in 0..to_write as usize {
                        let s = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin();
                        samples[i * 2] = s;
                        samples[i * 2 + 1] = s;
                    }
                    assert_eq!(((*(*render).vtable).ReleaseBuffer)(render, to_write, 0), S_OK);
                } else {
                    assert_eq!(
                        ((*(*render).vtable).ReleaseBuffer)(
                            render,
                            to_write,
                            AUDCLNT_BUFFERFLAGS_SILENT
                        ),
                        S_OK
                    );
                }
            }

            let mut freq = 0;
            let mut pos = 0;
            let mut qpc = 0;
            assert_eq!(((*(*clock).vtable).GetFrequency)(clock, &mut freq), S_OK);
            assert_eq!(freq, 48_000);
            assert_eq!(
                ((*(*clock).vtable).GetPosition)(clock, &mut pos, &mut qpc),
                S_OK
            );
            assert!(pos >= 480, "expected >= 480 frames played, got {pos}");
            assert!(qpc > 0);

            assert_eq!((vtbl.Reset)(client), AUDCLNT_E_NOT_STOPPED);
            assert_eq!((vtbl.Stop)(client), S_OK);
            assert_eq!((vtbl.Reset)(client), S_OK);
            assert_eq!(
                ((*(*clock).vtable).GetPosition)(clock, &mut pos, ptr::null_mut()),
                S_OK
            );
            assert_eq!(pos, 0);

            assert_eq!(((*(*vol).vtable).Release)(vol), 0);
            assert_eq!(((*(*clock).vtable).Release)(clock), 0);
            assert_eq!(((*(*render).vtable).Release)(render), 0);
            assert_eq!((vtbl.Release)(client), 0);
            assert_eq!(((*(*dev).vtable).Release)(dev), 0);
            assert_eq!(((*(*enumerator).vtable).Release)(enumerator), 0);
            assert_ne!(pengvin_win32::sync::CloseHandle(event), 0);
        }
    }

    #[test]
    fn i16_pcm_and_audio_client3_and_error_guards() {
        let (enumerator, dev, client) = activate_null_client();
        unsafe {
            let mut client3_raw = ptr::null_mut();
            assert_eq!(
                ((*(*client).vtable).QueryInterface)(client, &IID_IAUDIO_CLIENT3, &mut client3_raw),
                S_OK
            );
            let client3 = client3_raw.cast::<IAudioClient>();

            let pcm16 = WaveFormatEx {
                wFormatTag: WAVE_FORMAT_PCM,
                nChannels: 2,
                nSamplesPerSec: 44_100,
                nAvgBytesPerSec: 44_100 * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };

            let (mut def_p, mut fund_p, mut min_p, mut max_p) = (0, 0, 0, 0);
            assert_eq!(
                ((*(*client3).vtable).GetSharedModeEnginePeriod)(
                    client3,
                    &pcm16,
                    &mut def_p,
                    &mut fund_p,
                    &mut min_p,
                    &mut max_p
                ),
                S_OK
            );
            assert!(min_p > 0 && def_p >= min_p && max_p >= def_p);

            assert_eq!(
                ((*(*client3).vtable).InitializeSharedAudioStream)(
                    client3,
                    0,
                    def_p,
                    &pcm16,
                    ptr::null()
                ),
                S_OK
            );

            assert_eq!(
                ((*(*client3).vtable).SetEventHandle)(client3, ptr::dangling_mut::<c_void>()),
                AUDCLNT_E_EVENTHANDLE_NOT_EXPECTED
            );

            let mut buf_size = 0;
            assert_eq!(((*(*client3).vtable).GetBufferSize)(client3, &mut buf_size), S_OK);

            let mut render_raw = ptr::null_mut();
            assert_eq!(
                ((*(*client3).vtable).GetService)(client3, &IID_IAUDIO_RENDER_CLIENT, &mut render_raw),
                S_OK
            );
            let render = render_raw.cast::<IAudioRenderClient>();

            let mut data = ptr::null_mut();
            assert_eq!(
                ((*(*render).vtable).GetBuffer)(render, buf_size + 1, &mut data),
                AUDCLNT_E_BUFFER_TOO_LARGE
            );

            assert_eq!(((*(*render).vtable).GetBuffer)(render, 64, &mut data), S_OK);
            assert_eq!(
                ((*(*render).vtable).ReleaseBuffer)(render, 65, 0),
                AUDCLNT_E_INVALID_SIZE
            );
            assert_eq!(((*(*render).vtable).ReleaseBuffer)(render, 0, 0), S_OK);

            let padding = || {
                let mut padding = 0;
                assert_eq!(((*(*client3).vtable).GetCurrentPadding)(client3, &mut padding), S_OK);
                padding
            };
            let write = |frames: u32| {
                let mut data = ptr::null_mut();
                assert_eq!(((*(*render).vtable).GetBuffer)(render, frames, &mut data), S_OK);
                std::slice::from_raw_parts_mut(data.cast::<i16>(), frames as usize * 2).fill(16_384);
                assert_eq!(((*(*render).vtable).ReleaseBuffer)(render, frames, 0), S_OK);
            };
            // The sink's reserve (40 ms at the stream's 44.1 kHz) fills first, unseen: the title is told
            // the queue is empty and has its whole buffer to write, however much of it fills the reserve.
            let mut reserve = super::super::sink::reserve_frames(44_100) as u32;
            while reserve > 0 {
                let frames = reserve.min(buf_size);
                write(frames);
                reserve -= frames;
                assert_eq!(padding(), 0);
            }
            write(64);
            assert_eq!(padding(), 64);

            assert_eq!(((*(*render).vtable).Release)(render), 0);
            assert_eq!(((*(*client3).vtable).Release)(client3), 1);
            assert_eq!(((*(*client).vtable).Release)(client), 0);
            assert_eq!(((*(*dev).vtable).Release)(dev), 0);
            assert_eq!(((*(*enumerator).vtable).Release)(enumerator), 0);
        }
    }

    #[test]
    fn activate_audio_interface_async_completes_with_audio_client() {
        #[repr(C)]
        struct TestHandler {
            vtable: *const IActivateAudioInterfaceCompletionHandlerVtbl,
            called: AtomicBool,
            got_client: AtomicBool,
        }

        extern "win64" fn on_complete(
            this: *mut c_void,
            op: *mut IActivateAudioInterfaceAsyncOperation,
        ) -> HRESULT {
            let handler = unsafe { &*this.cast::<TestHandler>() };
            handler.called.store(true, Ordering::SeqCst);
            let mut hr = E_FAIL;
            let mut iface = ptr::null_mut();
            unsafe {
                if ((*(*op).vtable).GetActivateResult)(op, &mut hr, &mut iface) == S_OK
                    && hr == S_OK
                    && !iface.is_null()
                {
                    handler.got_client.store(true, Ordering::SeqCst);
                    let client = iface.cast::<IAudioClient>();
                    let _ = ((*(*client).vtable).Release)(client);
                }
            }
            S_OK
        }

        static TEST_HANDLER_VTBL: IActivateAudioInterfaceCompletionHandlerVtbl =
            IActivateAudioInterfaceCompletionHandlerVtbl {
                _query_interface: 0,
                _add_ref: 0,
                _release: 0,
                activate_completed: on_complete,
            };

        let mut handler = TestHandler {
            vtable: &TEST_HANDLER_VTBL,
            called: AtomicBool::new(false),
            got_client: AtomicBool::new(false),
        };
        let mut op_raw = ptr::null_mut();
        // SAFETY: static ids, a local out slot and, where taken, a live local handler.
        assert_eq!(
            unsafe {
                activate_audio_interface_async_impl(
                    Some(SinkBackend::Null),
                    ptr::null(),
                    &IID_IAUDIO_CLIENT,
                    ptr::null_mut(),
                    (&raw mut handler).cast(),
                    &mut op_raw,
                )
            },
            S_OK
        );
        assert!(handler.called.load(Ordering::SeqCst));
        assert!(handler.got_client.load(Ordering::SeqCst));
        assert!(!op_raw.is_null());
        unsafe {
            let op = op_raw.cast::<IActivateAudioInterfaceAsyncOperation>();
            assert_eq!(((*(*op).vtable).Release)(op), 0);
        }
    }
}
