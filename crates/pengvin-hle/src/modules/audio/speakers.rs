//! The speaker layout the title mixes for: stereo, 5.1 or 7.1.
//!
//! The title asks Windows for the device's mix format (`IAudioClient::GetMixFormat`) and the speakers
//! its spatial audio can address (`ISpatialAudioClient::GetNativeStaticObjectTypeMask`), and mixes
//! its static objects for those. Under Wine (larp) the answers came from the real device; here they
//! come from [`layout`]: `[audio] speakers`, or with `auto` the default PipeWire/PulseAudio output's
//! own channel map, asked once.
//!
//! Channels are always in Windows' order (`WAVEFORMATEXTENSIBLE`: the set bits of the channel mask,
//! lowest first: FL FR FC LFE BL BR … SL SR). Each output names those positions to its server
//! ([`spa_positions`], [`pulse_positions`]) or reorders them ([`alsa_order`]), so nothing reaches the
//! wrong speaker.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;
use std::time::Duration;

pub use crate::settings::Speakers;

pub(crate) const SPEAKER_FRONT_LEFT: u32 = 0x1;
pub(crate) const SPEAKER_FRONT_RIGHT: u32 = 0x2;
pub(crate) const SPEAKER_FRONT_CENTER: u32 = 0x4;
pub(crate) const SPEAKER_LOW_FREQUENCY: u32 = 0x8;
pub(crate) const SPEAKER_BACK_LEFT: u32 = 0x10;
pub(crate) const SPEAKER_BACK_RIGHT: u32 = 0x20;
pub(crate) const SPEAKER_FRONT_LEFT_OF_CENTER: u32 = 0x40;
pub(crate) const SPEAKER_FRONT_RIGHT_OF_CENTER: u32 = 0x80;
pub(crate) const SPEAKER_BACK_CENTER: u32 = 0x100;
pub(crate) const SPEAKER_SIDE_LEFT: u32 = 0x200;
pub(crate) const SPEAKER_SIDE_RIGHT: u32 = 0x400;

const FRONT: u32 = SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT;
const CENTER_LFE: u32 = SPEAKER_FRONT_CENTER | SPEAKER_LOW_FREQUENCY;
const BACK: u32 = SPEAKER_BACK_LEFT | SPEAKER_BACK_RIGHT;
const SIDE: u32 = SPEAKER_SIDE_LEFT | SPEAKER_SIDE_RIGHT;

/// `KSAUDIO_SPEAKER_STEREO`, `_5POINT1` (back pair), `_7POINT1_SURROUND`.
pub(crate) const STEREO: u32 = FRONT;
pub(crate) const SURROUND_51: u32 = FRONT | CENTER_LFE | BACK;
pub(crate) const SURROUND_71: u32 = FRONT | CENTER_LFE | BACK | SIDE;

/// How long `auto` waits for the sound server's answer before mixing for stereo.
const ASK_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub channels: u16,
    /// The `WAVEFORMATEXTENSIBLE` channel mask: which speakers, in bit order.
    pub mask: u32,
}

impl Layout {
    pub(crate) const fn of(mask: u32) -> Self {
        Self { channels: mask.count_ones() as u16, mask }
    }
}

/// The layout the title mixes for, decided once.
pub fn layout() -> Layout {
    static LAYOUT: OnceLock<Layout> = OnceLock::new();
    *LAYOUT.get_or_init(|| {
        // Without settings (unit tests) the server is not asked: stereo.
        let asked = crate::settings::try_settings().map_or(Speakers::Stereo, |s| s.speakers);
        let (layout, why) = match asked {
            Speakers::Stereo => (Layout::of(STEREO), "[audio] speakers".to_owned()),
            Speakers::Surround51 => (Layout::of(SURROUND_51), "[audio] speakers".to_owned()),
            Speakers::Surround71 => (Layout::of(SURROUND_71), "[audio] speakers".to_owned()),
            Speakers::Auto => match ask_default_output() {
                Ok((map, name)) => {
                    let layout = layout_for(mask_of_pulse_map(&map));
                    (layout, format!("the default output {name} ({} channels)", map.len()))
                }
                Err(why) => (Layout::of(STEREO), format!("the default output was not known ({why})")),
            },
        };
        tracing::info!(
            channels = layout.channels,
            mask = format_args!("{:#x}", layout.mask),
            from = %why,
            "audio: the title mixes for {}",
            name_of(layout)
        );
        layout
    })
}

fn name_of(layout: Layout) -> &'static str {
    match layout.mask {
        STEREO => "stereo",
        m if m.count_ones() == 6 => "5.1",
        m if m.count_ones() == 8 => "7.1",
        _ => "its own layout",
    }
}

/// The Windows mask for `channels` interleaved channels: this layout's when the count is its own,
/// else the usual one for that count.
pub(crate) fn mask_for(channels: u16) -> u32 {
    let ours = layout();
    if channels == ours.channels {
        return ours.mask;
    }
    match channels {
        1 => SPEAKER_FRONT_CENTER,
        2 => STEREO,
        4 => FRONT | BACK,
        5 => FRONT | SPEAKER_FRONT_CENTER | BACK,
        6 => SURROUND_51,
        7 => FRONT | CENTER_LFE | BACK | SPEAKER_BACK_CENTER,
        8 => SURROUND_71,
        n => (1u32 << u32::from(n.min(31))) - 1,
    }
}

/// The layout to mix for, given the speakers a device has: 7.1 or 5.1 when it has the front pair,
/// centre and LFE and the surround pairs for them; stereo otherwise.
fn layout_for(device: u32) -> Layout {
    let base = FRONT | CENTER_LFE;
    if device & base != base {
        return Layout::of(STEREO);
    }
    match (device & BACK == BACK, device & SIDE == SIDE) {
        (true, true) => Layout::of(SURROUND_71),
        (true, false) => Layout::of(SURROUND_51),
        // 5.1 with side speakers: the title's side objects play on them, its back ones beside them.
        (false, true) => Layout::of(base | SIDE),
        (false, false) => Layout::of(STEREO),
    }
}

pub(crate) fn supports(channels: u16, mask: u32) -> bool {
    mask.count_ones() == u32::from(channels)
        && matches!(
            mask,
            SPEAKER_FRONT_CENTER | STEREO | 0x7 | 0x33 | 0x603 | 0x37 | 0x607
                | SURROUND_51 | 0x60f | 0x13f | 0x70f | SURROUND_71
        )
}

/// The speakers of `mask` in channel order.
fn speakers(mask: u32) -> impl Iterator<Item = u32> {
    (0..32).map(|bit| 1u32 << bit).filter(move |s| mask & s != 0)
}

/// PulseAudio's channel positions (`pa_channel_position_t`) and the Windows speaker each is.
const PULSE: [(i32, u32); 11] = [
    (1, SPEAKER_FRONT_LEFT),
    (2, SPEAKER_FRONT_RIGHT),
    (3, SPEAKER_FRONT_CENTER),
    (4, SPEAKER_BACK_CENTER),
    (5, SPEAKER_BACK_LEFT),
    (6, SPEAKER_BACK_RIGHT),
    (7, SPEAKER_LOW_FREQUENCY),
    (8, SPEAKER_FRONT_LEFT_OF_CENTER),
    (9, SPEAKER_FRONT_RIGHT_OF_CENTER),
    (10, SPEAKER_SIDE_LEFT),
    (11, SPEAKER_SIDE_RIGHT),
];

/// SPA's channel positions (`spa_audio_channel`) and the Windows speaker each is.
const SPA: [(u32, u32); 11] = [
    (3, SPEAKER_FRONT_LEFT),
    (4, SPEAKER_FRONT_RIGHT),
    (5, SPEAKER_FRONT_CENTER),
    (6, SPEAKER_LOW_FREQUENCY),
    (7, SPEAKER_SIDE_LEFT),
    (8, SPEAKER_SIDE_RIGHT),
    (9, SPEAKER_FRONT_LEFT_OF_CENTER),
    (10, SPEAKER_FRONT_RIGHT_OF_CENTER),
    (11, SPEAKER_BACK_CENTER),
    (12, SPEAKER_BACK_LEFT),
    (13, SPEAKER_BACK_RIGHT),
];

fn mask_of_pulse_map(map: &[i32]) -> u32 {
    // Mono plays as the centre.
    map.iter()
        .map(|&p| if p == 0 { SPEAKER_FRONT_CENTER } else { PULSE.iter().find(|(q, _)| *q == p).map_or(0, |&(_, s)| s) })
        .fold(0, |mask, s| mask | s)
}

/// The SPA positions of `mask`, for a PipeWire format: `None` for mono and
/// stereo, which PipeWire places by count.
pub(crate) fn spa_positions(mask: u32) -> Option<Vec<u32>> {
    (mask.count_ones() > 2).then(|| {
        speakers(mask)
            .map(|s| SPA.iter().find(|(_, w)| *w == s).map_or(1, |&(p, _)| p))
            .collect()
    })
}

/// The PulseAudio positions of `mask`: `None` for mono and stereo.
pub(crate) fn pulse_positions(mask: u32) -> Option<Vec<i32>> {
    (mask.count_ones() > 2).then(|| {
        speakers(mask)
            .map(|s| PULSE.iter().find(|(_, w)| *w == s).map_or(12, |&(p, _)| p))
            .collect()
    })
}

/// For ALSA, which takes 5.1 as FL FR RL RR FC LFE (and 7.1 with SL SR after): the Windows channel
/// each ALSA channel takes, or `None` when the orders agree.
pub(crate) fn alsa_order(mask: u32) -> Option<Vec<usize>> {
    match mask {
        0x37 | 0x607 => Some(vec![0, 1, 3, 4, 2]),
        SURROUND_51 | 0x60f => Some(vec![0, 1, 4, 5, 2, 3]),
        0x13f => Some(vec![0, 1, 4, 5, 2, 3, 6]),
        0x70f => Some(vec![0, 1, 5, 6, 2, 3, 4]),
        SURROUND_71 => Some(vec![0, 1, 4, 5, 2, 3, 6, 7]),
        _ => None,
    }
}

/// The default output's channel map (`pa_channel_position_t` each) and name, from the sound server
/// (PipeWire's PulseAudio server, or PulseAudio), on a thread of its own so a server that never
/// answers costs `ASK_LIMIT` and no more.
fn ask_default_output() -> Result<(Vec<i32>, String), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("pengvin-audio-ask".into())
        .spawn(move || {
            let _ = tx.send(pulse::default_sink());
        })
        .map_err(|e| e.to_string())?;
    rx.recv_timeout(ASK_LIMIT).map_err(|e| format!("the sound server did not answer ({e})"))?
}

mod pulse {
    use super::*;

    type MainloopNew = unsafe extern "C" fn() -> *mut c_void;
    type MainloopGetApi = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
    type MainloopIterate = unsafe extern "C" fn(*mut c_void, c_int, *mut c_int) -> c_int;
    type MainloopFree = unsafe extern "C" fn(*mut c_void);
    type ContextNew = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
    type ContextConnect = unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *const c_void) -> c_int;
    type ContextGetState = unsafe extern "C" fn(*mut c_void) -> c_int;
    type ContextDisconnect = unsafe extern "C" fn(*mut c_void);
    type ContextUnref = unsafe extern "C" fn(*mut c_void);
    type SinkInfoCb = unsafe extern "C" fn(*mut c_void, *const SinkInfo, c_int, *mut c_void);
    type GetSinkInfoByName =
        unsafe extern "C" fn(*mut c_void, *const c_char, SinkInfoCb, *mut c_void) -> *mut c_void;
    type OperationGetState = unsafe extern "C" fn(*mut c_void) -> c_int;
    type OperationUnref = unsafe extern "C" fn(*mut c_void);

    const PA_CONTEXT_READY: c_int = 4;
    const PA_CONTEXT_FAILED: c_int = 5;
    const PA_CONTEXT_TERMINATED: c_int = 6;
    const PA_OPERATION_RUNNING: c_int = 0;
    /// Iterations of the main loop before giving up (each waits for an event).
    const MOST_ITERATIONS: usize = 400;

    /// The head of `pa_sink_info`: name, index, description, sample spec, channel map.
    #[repr(C)]
    pub(super) struct SinkInfo {
        name: *const c_char,
        index: u32,
        description: *const c_char,
        sample_spec: SampleSpec,
        channel_map: ChannelMap,
    }

    /// `pa_sample_spec` (12 bytes: the channel map after it starts on the next 4).
    #[repr(C)]
    struct SampleSpec {
        format: c_int,
        rate: u32,
        channels: u8,
    }

    /// `pa_channel_map`.
    #[repr(C)]
    struct ChannelMap {
        channels: u8,
        map: [c_int; 32],
    }

    #[derive(Default)]
    struct Answer {
        map: Option<(Vec<i32>, String)>,
        done: bool,
    }

    unsafe extern "C" fn sink_info(_: *mut c_void, info: *const SinkInfo, eol: c_int, data: *mut c_void) {
        // SAFETY: `data` is the `Answer` on `default_sink`'s stack, alive while the loop runs.
        let answer = unsafe { &mut *data.cast::<Answer>() };
        // SAFETY: the server's sink description, valid for this callback.
        if eol == 0
            && let Some(info) = unsafe { info.as_ref() }
        {
            let n = usize::from(info.channel_map.channels).min(32);
            let name = if info.description.is_null() {
                String::new()
            } else {
                // SAFETY: NUL-terminated string owned by the description.
                unsafe { CStr::from_ptr(info.description) }.to_string_lossy().into_owned()
            };
            answer.map = Some((info.channel_map.map[..n].to_vec(), name));
        }
        if eol != 0 {
            answer.done = true;
        }
    }

    pub(super) fn default_sink() -> Result<(Vec<i32>, String), String> {
        // SAFETY: NUL-terminated library name.
        let lib = unsafe { libc::dlopen(c"libpulse.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            return Err("no libpulse.so.0".into());
        }
        let sym = |name: &CStr| {
            // SAFETY: live handle, NUL-terminated name.
            let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
            (!p.is_null()).then_some(p).ok_or_else(|| format!("no {} in libpulse", name.to_string_lossy()))
        };
        // SAFETY: each symbol has the `<pulse/*.h>` signature given.
        let (mainloop_new, get_api, iterate, mainloop_free, context_new, connect, get_state, disconnect, unref, get_sink, op_state, op_unref) = unsafe {
            (
                std::mem::transmute::<*mut c_void, MainloopNew>(sym(c"pa_mainloop_new")?),
                std::mem::transmute::<*mut c_void, MainloopGetApi>(sym(c"pa_mainloop_get_api")?),
                std::mem::transmute::<*mut c_void, MainloopIterate>(sym(c"pa_mainloop_iterate")?),
                std::mem::transmute::<*mut c_void, MainloopFree>(sym(c"pa_mainloop_free")?),
                std::mem::transmute::<*mut c_void, ContextNew>(sym(c"pa_context_new")?),
                std::mem::transmute::<*mut c_void, ContextConnect>(sym(c"pa_context_connect")?),
                std::mem::transmute::<*mut c_void, ContextGetState>(sym(c"pa_context_get_state")?),
                std::mem::transmute::<*mut c_void, ContextDisconnect>(sym(c"pa_context_disconnect")?),
                std::mem::transmute::<*mut c_void, ContextUnref>(sym(c"pa_context_unref")?),
                std::mem::transmute::<*mut c_void, GetSinkInfoByName>(sym(c"pa_context_get_sink_info_by_name")?),
                std::mem::transmute::<*mut c_void, OperationGetState>(sym(c"pa_operation_get_state")?),
                std::mem::transmute::<*mut c_void, OperationUnref>(sym(c"pa_operation_unref")?),
            )
        };
        // SAFETY: the libpulse calls in their documented order; every object made is freed below.
        unsafe {
            let mainloop = mainloop_new();
            if mainloop.is_null() {
                return Err("pa_mainloop_new failed".into());
            }
            let context = context_new(get_api(mainloop), c"PengVIn".as_ptr());
            let result = if context.is_null() {
                Err("pa_context_new failed".to_owned())
            } else {
                let r = (|| {
                    if connect(context, std::ptr::null(), 0, std::ptr::null()) < 0 {
                        return Err("no sound server to connect to".to_owned());
                    }
                    let mut turns = 0;
                    loop {
                        match get_state(context) {
                            PA_CONTEXT_READY => break,
                            PA_CONTEXT_FAILED | PA_CONTEXT_TERMINATED => return Err("the sound server refused".into()),
                            _ => {}
                        }
                        turns += 1;
                        if turns > MOST_ITERATIONS || iterate(mainloop, 1, std::ptr::null_mut()) < 0 {
                            return Err("the sound server did not get ready".into());
                        }
                    }
                    let mut answer = Answer::default();
                    let op = get_sink(context, c"@DEFAULT_SINK@".as_ptr(), sink_info, (&raw mut answer).cast());
                    if op.is_null() {
                        return Err("the default output was not asked for".into());
                    }
                    while !answer.done && op_state(op) == PA_OPERATION_RUNNING && turns <= MOST_ITERATIONS {
                        turns += 1;
                        if iterate(mainloop, 1, std::ptr::null_mut()) < 0 {
                            break;
                        }
                    }
                    op_unref(op);
                    answer.map.ok_or_else(|| "no default output".to_owned())
                })();
                disconnect(context);
                unref(context);
                r
            };
            mainloop_free(mainloop);
            result
        }
    }

    #[cfg(test)]
    #[test]
    fn the_sink_info_head_has_pulses_layout() {
        assert_eq!(std::mem::offset_of!(SinkInfo, sample_spec), 24);
        assert_eq!(size_of::<SampleSpec>(), 12);
        assert_eq!(std::mem::offset_of!(SinkInfo, channel_map), 36);
        assert_eq!(std::mem::offset_of!(ChannelMap, map), 4);
        assert_eq!(size_of::<ChannelMap>(), 132);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_gets_the_layout_its_speakers_make() {
        // This machine's HDMI output: FL FR RL RR FC LFE.
        assert_eq!(layout_for(mask_of_pulse_map(&[1, 2, 5, 6, 3, 7])), Layout::of(SURROUND_51));
        assert_eq!(layout_for(mask_of_pulse_map(&[1, 2, 5, 6, 3, 7, 10, 11])), Layout::of(SURROUND_71));
        assert_eq!(layout_for(mask_of_pulse_map(&[1, 2])), Layout::of(STEREO));
        // Quad has no centre: stereo, not a guess at where the centre goes.
        assert_eq!(layout_for(mask_of_pulse_map(&[1, 2, 5, 6])), Layout::of(STEREO));
        assert_eq!(Layout::of(SURROUND_51).channels, 6);
        assert_eq!(Layout::of(SURROUND_71).channels, 8);
    }

    #[test]
    fn surround_channels_are_named_in_windows_order() {
        let order: Vec<u32> = speakers(SURROUND_71).collect();
        assert_eq!(
            order,
            [
                SPEAKER_FRONT_LEFT,
                SPEAKER_FRONT_RIGHT,
                SPEAKER_FRONT_CENTER,
                SPEAKER_LOW_FREQUENCY,
                SPEAKER_BACK_LEFT,
                SPEAKER_BACK_RIGHT,
                SPEAKER_SIDE_LEFT,
                SPEAKER_SIDE_RIGHT
            ]
        );
        assert_eq!(spa_positions(SURROUND_51).unwrap(), [3, 4, 5, 6, 12, 13]);
        assert_eq!(pulse_positions(SURROUND_51).unwrap(), [1, 2, 3, 7, 5, 6]);
        // ALSA's 5.1 is FL FR RL RR FC LFE: it takes Windows channels 0 1 4 5 2 3.
        assert_eq!(alsa_order(SURROUND_51).unwrap(), [0, 1, 4, 5, 2, 3]);
    }
}
