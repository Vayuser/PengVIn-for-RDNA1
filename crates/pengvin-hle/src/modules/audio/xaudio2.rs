#![allow(non_snake_case)]

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Weak};
use pengvin_probe::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use pengvin_win32::com::Guid;

use super::sink::{AudioSink, AudioSpec, SampleFormat, SinkBackend};

mod matrix;
use crate::modules::xgameruntime::{HRESULT, S_OK};

pub const XAUDIO2_E_INVALID_CALL: HRESULT = 0x8896_0001_u32 as i32;
pub const XAUDIO2_E_DEVICE_INVALIDATED: HRESULT = 0x8896_0004_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;

use super::census::{REFUSED_EFFECTS, REFUSED_FORMAT, REFUSED_WMA};

pub fn refused_calls() -> u64 {
    super::census::xaudio2_refused()
}

fn refuse(why: usize) {
    super::census::xaudio2_refuse(why);
}

/// Writes `value` to an out-parameter of a method the title called: `E_POINTER` if null, else
/// `S_OK`. Only for a pointer the title passed to one of our exports or COM methods, which their
/// contract makes room for a `T`.
pub(crate) fn title_out<T>(at: *mut T, value: T) -> HRESULT {
    if at.is_null() {
        return E_POINTER;
    }
    // SAFETY: non-null, and room for a `T` per the title's contract (this fn's doc); written
    // unaligned, as the title's structures may be packed.
    unsafe { at.write_unaligned(value) };
    S_OK
}

/// Reads an in-parameter of a method the title called, `None` if null. As [`title_out`]: only for
/// a pointer the title passed to one of our exports or COM methods, which points at a `T`.
pub(crate) fn title_in<T: Copy>(at: *const T) -> Option<T> {
    // SAFETY: checked non-null; a `T` per the title's contract (this fn's doc), read unaligned as
    // the title's structures may be packed.
    (!at.is_null()).then(|| unsafe { at.read_unaligned() })
}

/// A copy of the `n` values of an array the title passed, `None` if null. As [`title_in`]: only
/// for a pointer the title passed to one of this file's methods, which holds `n` aligned `T`s.
fn title_array<T: Copy>(at: *const T, n: usize) -> Option<Vec<T>> {
    // SAFETY: checked non-null; `n` aligned `T`s per the title's contract (this fn's doc).
    (!at.is_null()).then(|| unsafe { std::slice::from_raw_parts(at, n) }.to_vec())
}

/// Copies `values` to an array the title passed room for: `E_POINTER` if null, else `S_OK`. As
/// [`title_out`]: only for a pointer the title passed to one of this file's methods, which makes
/// room for `values.len()` `T`s.
fn title_out_array<T: Copy>(at: *mut T, values: &[T]) -> HRESULT {
    if at.is_null() {
        return E_POINTER;
    }
    // SAFETY: non-null, and room for `values.len()` `T`s per the method's contract (this fn's
    // doc); a title array does not overlap our `values`.
    unsafe { ptr::copy_nonoverlapping(values.as_ptr(), at, values.len()) };
    S_OK
}

fn invalid(why: std::fmt::Arguments) -> HRESULT {
    tracing::warn!("XAudio2: {why}; E_INVALIDARG");
    E_INVALIDARG
}

const IID_IUNKNOWN: Guid = Guid::from_fields(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
pub const IID_IXAUDIO2: Guid = Guid::from_fields(
    0x2B02_E3CF,
    0x2E0B,
    0x4EC3,
    [0xBE, 0x45, 0x1B, 0x2A, 0x3F, 0xE7, 0x21, 0x0D],
);
const SUBTYPE_PCM: Guid = Guid::from_fields(
    0x0000_0001,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
);
const SUBTYPE_FLOAT: Guid = Guid::from_fields(
    0x0000_0003,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
);

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

pub const VOICE_NOPITCH: u32 = 0x2;
pub const VOICE_NOSRC: u32 = 0x4;
pub const VOICE_USEFILTER: u32 = 0x8;
pub const SEND_USEFILTER: u32 = 0x80;
pub const END_OF_STREAM: u32 = 0x40;
pub const VOICE_NOSAMPLESPLAYED: u32 = 0x100;
pub const LOOP_INFINITE: u32 = 255;
const MAX_LOOP_COUNT: u32 = 254;
const MAX_QUEUED_BUFFERS: usize = 64;
const MAX_CHANNELS: u32 = 64;
const MAX_MASTER_CHANNELS: u32 = 8;
const MIN_RATE: u32 = 1_000;
const MAX_RATE: u32 = 200_000;
const MIN_RATIO: f32 = 1.0 / 1024.0;
const MAX_RATIO: f32 = 1024.0;
const MAX_FILTER_FREQUENCY: f32 = 1.0;
const MAX_FILTER_ONE_OVER_Q: f32 = 1.5;
const MAX_VOLUME: f32 = 16_777_216.0;
const DEFAULT_RATE: u32 = 48_000;
const QUANTUM_MS: u32 = 10;

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct WaveFormatEx {
    pub tag: u16,
    pub channels: u16,
    pub rate: u32,
    pub bytes_per_second: u32,
    pub block_align: u16,
    pub bits: u16,
    pub extra: u16,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct WaveFormatExtensible {
    pub format: WaveFormatEx,
    pub valid_bits: u16,
    pub channel_mask: u32,
    pub sub_format: Guid,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct Buffer {
    pub flags: u32,
    pub audio_bytes: u32,
    pub audio_data: *const u8,
    pub play_begin: u32,
    pub play_length: u32,
    pub loop_begin: u32,
    pub loop_length: u32,
    pub loop_count: u32,
    pub context: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct VoiceState {
    pub context: usize,
    pub buffers_queued: u32,
    pub samples_played: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VoiceDetails {
    pub creation_flags: u32,
    pub active_flags: u32,
    pub input_channels: u32,
    pub input_sample_rate: u32,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct SendDescriptor {
    pub flags: u32,
    pub output: *mut VoiceObject,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct VoiceSends {
    pub count: u32,
    pub sends: *const SendDescriptor,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct EffectChain {
    pub count: u32,
    pub descriptors: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct FilterParameters {
    pub kind: u32,
    pub frequency: f32,
    pub one_over_q: f32,
}

#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct PerformanceData {
    pub audio_cycles: u64,
    pub total_cycles: u64,
    pub min_cycles_per_quantum: u32,
    pub max_cycles_per_quantum: u32,
    pub memory_bytes: u32,
    pub latency_samples: u32,
    pub glitches: u32,
    pub active_source_voices: u32,
    pub total_source_voices: u32,
    pub active_submix_voices: u32,
    pub active_resamplers: u32,
    pub active_matrix_mixes: u32,
    pub active_xma_source_voices: u32,
    pub active_xma_streams: u32,
}

const _: () = {
    assert!(size_of::<WaveFormatEx>() == 18);
    assert!(size_of::<WaveFormatExtensible>() == 40);
    assert!(size_of::<Buffer>() == 44);
    assert!(std::mem::offset_of!(Buffer, audio_data) == 8);
    assert!(std::mem::offset_of!(Buffer, context) == 36);
    assert!(size_of::<VoiceState>() == 20);
    assert!(std::mem::offset_of!(VoiceState, buffers_queued) == 8);
    assert!(std::mem::offset_of!(VoiceState, samples_played) == 12);
    assert!(size_of::<SendDescriptor>() == 12);
    assert!(size_of::<VoiceSends>() == 12);
    assert!(size_of::<PerformanceData>() == 64);
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Encoding {
    Int(u16),
    Float,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Format {
    encoding: Encoding,
    channels: u32,
    rate: u32,
    block: u32,
}

impl Format {
    pub fn pcm16(channels: u32, rate: u32) -> Format {
        Format {
            encoding: Encoding::Int(16),
            channels,
            rate,
            block: channels * 2,
        }
    }

    fn read(format: *const WaveFormatEx) -> Result<Format, HRESULT> {
        let f = title_in(format).ok_or(E_POINTER)?;
        let (tag, bits) = (f.tag, f.bits);
        let encoding = match tag {
            WAVE_FORMAT_PCM if matches!(bits, 8 | 16 | 24 | 32) => Encoding::Int(bits),
            WAVE_FORMAT_IEEE_FLOAT if bits == 32 => Encoding::Float,
            WAVE_FORMAT_EXTENSIBLE if f.extra >= 22 => {
                // `extra >= 22` says the title's format is a whole `WAVEFORMATEXTENSIBLE`.
                let x = title_in(format.cast::<WaveFormatExtensible>()).ok_or(E_POINTER)?;
                let (sub, valid) = (x.sub_format, x.valid_bits);
                match sub {
                    s if s == SUBTYPE_PCM && matches!(bits, 8 | 16 | 24 | 32) && valid <= bits => {
                        Encoding::Int(bits)
                    }
                    s if s == SUBTYPE_FLOAT && bits == 32 => Encoding::Float,
                    _ => {
                        tracing::warn!(
                            ?sub,
                            bits,
                            "XAudio2: a source format this engine does not decode"
                        );
                        refuse(REFUSED_FORMAT);
                        return Err(E_INVALIDARG);
                    }
                }
            }
            _ => {
                tracing::warn!(
                    tag = format_args!("{tag:#x}"),
                    bits,
                    "XAudio2: a source format this engine does not decode"
                );
                refuse(REFUSED_FORMAT);
                return Err(E_INVALIDARG);
            }
        };
        let channels = u32::from(f.channels);
        let rate = f.rate;
        let block = u32::from(f.block_align);
        if !(1..=MAX_CHANNELS).contains(&channels)
            || !(MIN_RATE..=MAX_RATE).contains(&rate)
            || block != channels * u32::from(bits / 8)
        {
            return Err(invalid(format_args!(
                "a source format of {channels} channels at {rate} Hz, {bits} bits, block align {block}"
            )));
        }
        Ok(Format {
            encoding,
            channels,
            rate,
            block,
        })
    }

    fn sample(&self, data: usize, frame: u64, channel: u32) -> f32 {
        let at = data + (frame * u64::from(self.block)) as usize;
        // SAFETY: `data` is the title's buffer of `total` frames (`Queued::from`), live until its
        // OnBufferEnd; the only caller, `pull`, asks `frame < end <= total` and `channel <
        // channels`.
        unsafe {
            match self.encoding {
                Encoding::Int(8) => {
                    (f32::from(*(at as *const u8).add(channel as usize)) - 128.0) / 128.0
                }
                Encoding::Int(16) => {
                    f32::from((at as *const i16).add(channel as usize).read_unaligned()) / 32_768.0
                }
                Encoding::Int(24) => {
                    let p = (at as *const u8).add(channel as usize * 3);
                    let v = i32::from_le_bytes([0, *p, *p.add(1), *p.add(2)]) >> 8;
                    v as f32 / 8_388_608.0
                }
                Encoding::Int(_) => {
                    (at as *const i32).add(channel as usize).read_unaligned() as f32
                        / (1u32 << 31) as f32
                }
                Encoding::Float => (at as *const f32).add(channel as usize).read_unaligned(),
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Queued {
    data: usize,
    end: u64,
    loop_begin: u64,
    loop_end: u64,
    loops: u32,
    context: usize,
    flags: u32,
    cursor: u64,
    started: bool,
}

impl Queued {
    fn from(buffer: &Buffer, format: &Format) -> Result<Queued, HRESULT> {
        let (bytes, data) = (buffer.audio_bytes, buffer.audio_data);
        if bytes % format.block != 0 || (bytes != 0 && data.is_null()) {
            return Err(XAUDIO2_E_INVALID_CALL);
        }
        let total = u64::from(bytes / format.block);
        let begin = u64::from(buffer.play_begin);
        let end = match buffer.play_length {
            0 => total,
            n => begin + u64::from(n),
        };
        if begin > end || end > total {
            return Err(XAUDIO2_E_INVALID_CALL);
        }
        let loops = buffer.loop_count;
        let (loop_begin, loop_end) = if loops == 0 {
            (begin, end)
        } else {
            let loop_begin = u64::from(buffer.loop_begin);
            let loop_end = match buffer.loop_length {
                0 => end,
                n => loop_begin + u64::from(n),
            };
            if (loops > MAX_LOOP_COUNT && loops != LOOP_INFINITE)
                || loop_begin >= loop_end
                || loop_end > end
            {
                return Err(XAUDIO2_E_INVALID_CALL);
            }
            (loop_begin, loop_end)
        };
        Ok(Queued {
            data: data as usize,
            end,
            loop_begin,
            loop_end,
            loops,
            context: buffer.context as usize,
            flags: buffer.flags,
            cursor: begin,
            started: false,
        })
    }

    fn frames_left(&self) -> u64 {
        if self.loops == LOOP_INFINITE {
            return u64::MAX / 4;
        }
        let looped = u64::from(self.loops) * (self.loop_end - self.loop_begin);
        let stop = if self.loops > 0 {
            self.loop_end
        } else {
            self.end
        };
        stop.saturating_sub(self.cursor)
            + looped
            + if self.loops > 0 {
                self.end - self.loop_end
            } else {
                0
            }
    }
}

#[derive(Clone, Debug)]
struct Filter {
    params: FilterParameters,
    low: Vec<f32>,
    band: Vec<f32>,
}

impl Filter {
    fn new(channels: u32) -> Filter {
        Filter {
            params: FilterParameters {
                kind: 0,
                frequency: MAX_FILTER_FREQUENCY,
                one_over_q: 1.0,
            },
            low: vec![0.0; channels as usize],
            band: vec![0.0; channels as usize],
        }
    }

    fn valid(p: &FilterParameters) -> bool {
        p.kind <= 5
            && (0.0..=MAX_FILTER_FREQUENCY).contains(&p.frequency)
            && p.one_over_q > 0.0
            && p.one_over_q <= MAX_FILTER_ONE_OVER_Q
    }

    fn bypassed(&self) -> bool {
        self.params.kind == 0 && self.params.frequency >= MAX_FILTER_FREQUENCY
    }

    fn run(&mut self, frames: &mut [f32], channels: usize) {
        if self.bypassed() {
            return;
        }
        let FilterParameters {
            kind,
            frequency: f,
            one_over_q: q,
        } = self.params;
        for frame in frames.chunks_exact_mut(channels) {
            for (c, x) in frame.iter_mut().enumerate() {
                let (low, band) = (&mut self.low[c], &mut self.band[c]);
                *x = match kind {
                    4 => {
                        *low += f * (*x - *low);
                        *low
                    }
                    5 => {
                        *low += f * (*x - *low);
                        *x - *low
                    }
                    _ => {
                        *low += f * *band;
                        let high = *x - *low - q * *band;
                        *band += f * high;
                        match kind {
                            0 => *low,
                            1 => *band,
                            2 => high,
                            _ => high + *low,
                        }
                    }
                };
            }
        }
    }
}

#[derive(Clone, Debug)]
struct Route {
    to: u64,
    matrix: Vec<f32>,
    filter: Option<Filter>,
}

#[derive(Debug)]
struct Source {
    format: Format,
    queue: VecDeque<Queued>,
    running: bool,
    ratio: f32,
    max_ratio: f32,
    played: u64,
    a: Vec<f32>,
    b: Vec<f32>,
    t: f64,
    primed: bool,
    callback: usize,
}

#[derive(Debug)]
enum Kind {
    Source(Box<Source>),
    Submix { stage: u32 },
    Master { mask: u32 },
}

#[derive(Debug)]
struct Voice {
    object: usize,
    kind: Kind,
    flags: u32,
    channels: u32,
    rate: u32,
    volume: f32,
    channel_volumes: Vec<f32>,
    routes: Vec<Route>,
    filter: Option<Filter>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    PassStart(usize, u32),
    PassEnd(usize),
    StreamEnd(usize),
    BufferStart(usize, usize),
    BufferEnd(usize, usize),
    LoopEnd(usize, usize),
}

type Op = Box<dyn FnOnce(&mut Graph) + Send>;

#[derive(Default)]
pub struct Graph {
    voices: BTreeMap<u64, Voice>,
    objects: HashMap<usize, u64>,
    next: u64,
    master: Option<u64>,
    sink: Option<AudioSink>,
    running: bool,
    quit: bool,
    stopped: bool,
    engine_callbacks: Vec<usize>,
    pending: Vec<(u32, Op)>,
    flushed: Vec<(u64, Event)>,
}

pub fn default_matrix(src: u32, dst: u32) -> Vec<f32> {
    let (s, d) = (src as usize, dst as usize);
    if (1..=8).contains(&s) && (1..=8).contains(&d) {
        return matrix::DEFAULTS[s - 1][d - 1].to_vec();
    }
    let mut m = vec![0.0; s * d];
    if s == d {
        (0..s).for_each(|i| m[i * s + i] = 1.0);
    } else if s == 1 {
        (0..d.min(2)).for_each(|o| m[o] = 1.0);
    } else if d == 1 {
        m.iter_mut().for_each(|v| *v = 1.0 / s as f32);
    } else {
        (0..s.min(d)).for_each(|i| m[i * s + i] = 1.0);
    }
    m
}

impl Source {
    fn pull(&mut self, callback: usize, events: &mut Vec<Event>) -> Option<Vec<f32>> {
        loop {
            let q = self.queue.front_mut()?;
            if !q.started {
                q.started = true;
                events.push(Event::BufferStart(callback, q.context));
            }
            let stop = if q.loops > 0 { q.loop_end } else { q.end };
            if q.cursor >= stop {
                if q.loops > 0 {
                    q.cursor = q.loop_begin;
                    if q.loops != LOOP_INFINITE {
                        q.loops -= 1;
                    }
                    events.push(Event::LoopEnd(callback, q.context));
                    continue;
                }
                let done = self.queue.pop_front()?;
                events.push(Event::BufferEnd(callback, done.context));
                if done.flags & END_OF_STREAM != 0 {
                    events.push(Event::StreamEnd(callback));
                    self.played = 0;
                }
                continue;
            }
            let frame = (0..self.format.channels)
                .map(|c| self.format.sample(q.data, q.cursor, c))
                .collect();
            q.cursor += 1;
            self.played += 1;
            return Some(frame);
        }
    }

    fn render(
        &mut self,
        frames: usize,
        out_rate: u32,
        callback: usize,
        events: &mut Vec<Event>,
    ) -> Vec<f32> {
        let channels = self.format.channels as usize;
        let mut out = vec![0.0; frames * channels];
        if !self.running {
            return out;
        }
        let step = f64::from(self.format.rate) * f64::from(self.ratio) / f64::from(out_rate);
        if !self.primed {
            let Some(first) = self.pull(callback, events) else {
                return out;
            };
            self.a = first;
            self.b = self
                .pull(callback, events)
                .unwrap_or_else(|| vec![0.0; channels]);
            self.t = 0.0;
            self.primed = true;
        }
        for frame in out.chunks_exact_mut(channels) {
            let t = self.t as f32;
            for (c, x) in frame.iter_mut().enumerate() {
                *x = self.a[c] + (self.b[c] - self.a[c]) * t;
            }
            self.t += step;
            while self.t >= 1.0 {
                self.t -= 1.0;
                std::mem::swap(&mut self.a, &mut self.b);
                match self.pull(callback, events) {
                    Some(next) => self.b = next,
                    None => {
                        self.b.iter_mut().for_each(|v| *v = 0.0);
                        if self.a.iter().all(|v| *v == 0.0) && self.queue.is_empty() {
                            self.primed = false;
                        }
                    }
                }
            }
        }
        out
    }

    fn frames_wanted(&self, frames: usize, out_rate: u32) -> u64 {
        let step = f64::from(self.format.rate) * f64::from(self.ratio) / f64::from(out_rate);
        let wanted = (frames as f64 * step).ceil() as u64 + 1;
        let queued: u64 = self
            .queue
            .iter()
            .map(Queued::frames_left)
            .fold(0, u64::saturating_add);
        wanted.saturating_sub(queued)
    }
}

impl Graph {
    fn add(&mut self, voice: Voice) -> u64 {
        self.next += 1;
        let id = self.next;
        self.objects.insert(voice.object, id);
        self.voices.insert(id, voice);
        id
    }

    fn id_of(&self, object: *mut VoiceObject) -> Option<u64> {
        self.objects.get(&(object as usize)).copied()
    }

    fn defer(&mut self, set: u32, op: Op) {
        if set == 0 {
            op(self);
        } else {
            self.pending.push((set, op));
        }
    }

    fn commit(&mut self, set: u32) {
        let (now, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|(s, _)| set == 0 || *s == set);
        self.pending = later;
        for (_, op) in now {
            op(self);
        }
    }

    pub fn add_master(&mut self, object: usize, channels: u32, rate: u32) -> u64 {
        let id = self.add(Voice {
            object,
            kind: Kind::Master {
                mask: super::speakers::mask_for(channels as u16),
            },
            flags: 0,
            channels,
            rate,
            volume: 1.0,
            channel_volumes: vec![1.0; channels as usize],
            routes: Vec::new(),
            filter: None,
        });
        self.master = Some(id);
        id
    }

    fn routes_to(&self, from_channels: u32, sends: &[(u64, bool)]) -> Vec<Route> {
        sends
            .iter()
            .map(|&(to, filtered)| Route {
                to,
                matrix: default_matrix(from_channels, self.voices[&to].channels),
                filter: filtered.then(|| Filter::new(from_channels)),
            })
            .collect()
    }

    fn default_sends(&self) -> Result<Vec<(u64, bool)>, HRESULT> {
        Ok(vec![(self.master.ok_or(XAUDIO2_E_INVALID_CALL)?, false)])
    }

    pub fn add_source(
        &mut self,
        object: usize,
        format: Format,
        flags: u32,
        max_ratio: f32,
        callback: usize,
        sends: Option<Vec<(u64, bool)>>,
    ) -> Result<u64, HRESULT> {
        let sends = match sends {
            Some(s) => s,
            None => self.default_sends()?,
        };
        let routes = self.routes_to(format.channels, &sends);
        let source = Source {
            format,
            queue: VecDeque::new(),
            running: false,
            ratio: 1.0,
            max_ratio: max_ratio.clamp(MIN_RATIO, MAX_RATIO),
            played: 0,
            a: vec![0.0; format.channels as usize],
            b: vec![0.0; format.channels as usize],
            t: 0.0,
            primed: false,
            callback,
        };
        Ok(self.add(Voice {
            object,
            kind: Kind::Source(Box::new(source)),
            flags,
            channels: format.channels,
            rate: format.rate,
            volume: 1.0,
            channel_volumes: vec![1.0; format.channels as usize],
            routes,
            filter: (flags & VOICE_USEFILTER != 0).then(|| Filter::new(format.channels)),
        }))
    }

    pub fn add_submix(
        &mut self,
        object: usize,
        channels: u32,
        rate: u32,
        flags: u32,
        stage: u32,
        sends: Option<Vec<(u64, bool)>>,
    ) -> Result<u64, HRESULT> {
        let sends = match sends {
            Some(s) => s,
            None => self.default_sends()?,
        };
        let routes = self.routes_to(channels, &sends);
        Ok(self.add(Voice {
            object,
            kind: Kind::Submix { stage },
            flags,
            channels,
            rate,
            volume: 1.0,
            channel_volumes: vec![1.0; channels as usize],
            routes,
            filter: (flags & VOICE_USEFILTER != 0).then(|| Filter::new(channels)),
        }))
    }

    fn check_sends(&self, from: u64, sends: &[(u64, bool)]) -> bool {
        let from_stage = match self.voices.get(&from).map(|v| &v.kind) {
            Some(Kind::Submix { stage }) => Some(*stage),
            _ => None,
        };
        sends.iter().all(|(to, _)| {
            *to != from
                && match self.voices.get(to).map(|v| &v.kind) {
                    Some(Kind::Master { .. }) => true,
                    Some(Kind::Submix { stage }) => from_stage.is_none_or(|s| *stage > s),
                    _ => false,
                }
        })
    }

    pub fn submit(&mut self, id: u64, buffer: &Buffer) -> HRESULT {
        let Some(Kind::Source(source)) = self.voices.get_mut(&id).map(|v| &mut v.kind) else {
            return XAUDIO2_E_INVALID_CALL;
        };
        if source.queue.len() >= MAX_QUEUED_BUFFERS {
            return XAUDIO2_E_INVALID_CALL;
        }
        match Queued::from(buffer, &source.format) {
            Ok(q) => {
                source.queue.push_back(q);
                S_OK
            }
            Err(hr) => hr,
        }
    }

    fn source(&mut self, id: u64) -> Option<&mut Source> {
        match &mut self.voices.get_mut(&id)?.kind {
            Kind::Source(s) => Some(s),
            _ => None,
        }
    }

    pub fn state(&self, id: u64) -> VoiceState {
        match self.voices.get(&id).map(|v| &v.kind) {
            Some(Kind::Source(s)) => VoiceState {
                context: s.queue.front().map_or(0, |q| q.context),
                buffers_queued: s.queue.len() as u32,
                samples_played: s.played,
            },
            _ => VoiceState::default(),
        }
    }

    fn flush(&mut self, id: u64) -> HRESULT {
        let Some(s) = self.source(id) else {
            return XAUDIO2_E_INVALID_CALL;
        };
        let keep = usize::from(s.running && s.queue.front().is_some_and(|q| q.started));
        if keep == 0 {
            s.primed = false;
        }
        let callback = s.callback;
        let ends: Vec<(u64, Event)> = s
            .queue
            .drain(keep..)
            .map(|q| (id, Event::BufferEnd(callback, q.context)))
            .collect();
        if callback != 0 {
            self.flushed.extend(ends);
        }
        S_OK
    }

    fn buffer_starts(&mut self) -> Vec<Event> {
        self.voices
            .values_mut()
            .filter_map(|v| match &mut v.kind {
                Kind::Source(s) if s.running => {
                    let q = s.queue.front_mut()?;
                    if q.started {
                        return None;
                    }
                    q.started = true;
                    (s.callback != 0).then_some(Event::BufferStart(s.callback, q.context))
                }
                _ => None,
            })
            .collect()
    }

    fn pass_starts(&self, frames: usize) -> Vec<(usize, u32)> {
        let Some(rate) = self
            .master
            .and_then(|m| self.voices.get(&m))
            .map(|m| m.rate)
        else {
            return Vec::new();
        };
        self.voices
            .values()
            .filter_map(|v| match &v.kind {
                Kind::Source(s) if s.running && s.callback != 0 => {
                    let wanted = s.frames_wanted(frames, rate) * u64::from(s.format.block);
                    Some((s.callback, wanted.min(u64::from(u32::MAX)) as u32))
                }
                _ => None,
            })
            .collect()
    }

    fn running_callbacks(&self) -> Vec<usize> {
        self.voices
            .values()
            .filter_map(|v| match &v.kind {
                Kind::Source(s) if s.running && s.callback != 0 => Some(s.callback),
                _ => None,
            })
            .collect()
    }

    pub fn render(&mut self, frames: usize, events: &mut Vec<Event>) -> Option<Vec<f32>> {
        let master = self.master?;
        let rate = self.voices.get(&master)?.rate;
        let channels: HashMap<u64, u32> = self
            .voices
            .iter()
            .map(|(id, v)| (*id, v.channels))
            .collect();
        let mut inputs: HashMap<u64, Vec<f32>> = self
            .voices
            .iter()
            .filter(|(_, v)| !matches!(v.kind, Kind::Source(_)))
            .map(|(id, v)| (*id, vec![0.0; frames * v.channels as usize]))
            .collect();
        let mut order: Vec<(u32, u64)> = self
            .voices
            .iter()
            .filter_map(|(id, v)| match v.kind {
                Kind::Source(_) => Some((0, *id)),
                Kind::Submix { stage } => Some((stage.saturating_add(1), *id)),
                Kind::Master { .. } => None,
            })
            .collect();
        order.sort_unstable();
        for (_, id) in order {
            let voice = self.voices.get_mut(&id)?;
            let n = voice.channels as usize;
            let mut signal = match &mut voice.kind {
                Kind::Source(s) => {
                    let callback = s.callback;
                    s.render(frames, rate, callback, events)
                }
                _ => inputs.remove(&id).unwrap_or_else(|| vec![0.0; frames * n]),
            };
            if let Some(filter) = &mut voice.filter {
                filter.run(&mut signal, n);
            }
            for frame in signal.chunks_exact_mut(n) {
                for (x, gain) in frame.iter_mut().zip(&voice.channel_volumes) {
                    *x *= voice.volume * gain;
                }
            }
            for route in &mut voice.routes {
                let Some(dst) = inputs.get_mut(&route.to) else {
                    continue;
                };
                let d = channels[&route.to] as usize;
                let mut routed;
                let from = match &mut route.filter {
                    Some(filter) => {
                        routed = signal.clone();
                        filter.run(&mut routed, n);
                        &routed
                    }
                    None => &signal,
                };
                for (src, out) in from.chunks_exact(n).zip(dst.chunks_exact_mut(d)) {
                    for (o, y) in out.iter_mut().enumerate() {
                        *y += route.matrix[o * n..(o + 1) * n]
                            .iter()
                            .zip(src)
                            .map(|(m, x)| m * x)
                            .sum::<f32>();
                    }
                }
            }
        }
        let voice = self.voices.get(&master)?;
        let mut out = inputs.remove(&master)?;
        for frame in out.chunks_exact_mut(voice.channels as usize) {
            for (x, gain) in frame.iter_mut().zip(&voice.channel_volumes) {
                *x *= voice.volume * gain;
            }
        }
        Some(out)
    }
}

/// What the title's voice pointer points at: the address of the voice's vtable.
#[repr(C)]
pub struct VoiceObject {
    vtable: usize,
}

/// A voice handed to the title: the object at its address, its engine and its id in the graph.
#[derive(Clone)]
struct Live {
    /// Held so the address stays this voice's while a call holds the `Live`.
    _object: Arc<VoiceObject>,
    engine: Arc<Engine>,
    id: u64,
}

impl Live {
    /// `f` on the graph and this voice's id, under the graph lock; `missing` once the voice has
    /// been destroyed.
    fn with<T>(&self, missing: T, f: impl FnOnce(&mut Graph, u64) -> T) -> T {
        let mut g = self.engine.lock();
        if g.voices.contains_key(&self.id) {
            f(&mut g, self.id)
        } else {
            missing
        }
    }
}

/// Every voice handed to the title and not yet destroyed, by its address.
///
/// A call on one of our objects is answered from a table, never by reading the title's pointer.
/// Begins: when the object is published to the title. During a call: the call holds the object
/// (`Arc`) from its one lookup to its return, so a concurrent destroy or release cannot free it
/// or let another object take its address mid-call. Ends: when the object is destroyed or its
/// last reference released; from then until the allocator reuses the address, the pointer is
/// refused (`E_POINTER`, `XAUDIO2_E_INVALID_CALL`, a count of 0).
///
/// Not covered: COM objects the title calls through must have their address as handle; once a
/// later object of the same kind is allocated there, a stale pointer is that object's pointer
/// and is answered as it, as on the console; we never read freed memory but cannot tell the two
/// apart. Same for a voice passed as an argument and for task-queue port handles. APU
/// connections and task-queue handles are opaque, so they are generated numbers never reused: a
/// disconnected or closed handle is refused for the rest of the process. A task-queue handle
/// also resolves, borrowed, while the runtime itself still owns the queue (pending delayed
/// callback, in-flight XAsync work, process queue): usable and duplicable, closing it does
/// nothing.
static LIVE: Mutex<BTreeMap<usize, Live>> = Mutex::new(BTreeMap::new());

fn live() -> MutexGuard<'static, BTreeMap<usize, Live>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the title's engine pointer points at: the address of the engine's vtable.
#[repr(C)]
pub struct XAudio2 {
    vtable: usize,
    engine: Arc<Engine>,
}

/// Every engine handed to the title and not yet released, by its address, with its reference
/// count. A call on an engine is answered from here, so a released engine's pointer is refused,
/// not read.
static ENGINES: Mutex<BTreeMap<usize, (Arc<XAudio2>, u32)>> = Mutex::new(BTreeMap::new());

fn engines() -> MutexGuard<'static, BTreeMap<usize, (Arc<XAudio2>, u32)>> {
    ENGINES.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Engine {
    graph: Mutex<Graph>,
    wake: Condvar,
    dispatch: Mutex<()>,
    backend: Option<SinkBackend>,
}

thread_local! {
    static ON_MIXER: Cell<bool> = const { Cell::new(false) };
}

impl Engine {
    fn lock(&self) -> MutexGuard<'_, Graph> {
        self.graph.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn quiet<T>(&self, f: impl FnOnce() -> T) -> T {
        if ON_MIXER.with(Cell::get) {
            return f();
        }
        let _held = self.dispatch.lock().unwrap_or_else(|e| e.into_inner());
        f()
    }

    fn mix(self: &Arc<Self>) {
        ON_MIXER.with(|m| m.set(true));
        loop {
            let g = self.lock();
            if g.quit {
                break;
            }
            let frames = g
                .master
                .and_then(|m| g.voices.get(&m))
                .map_or(0, |m| (m.rate * QUANTUM_MS / 1000) as usize);
            let ready = g.running
                && frames > 0
                && g.sink
                    .as_ref()
                    .is_some_and(|s| s.available_write_frames() as usize >= frames);
            if !ready {
                let wait = Duration::from_millis(u64::from(QUANTUM_MS / 2));
                drop(
                    self.wake
                        .wait_timeout(g, wait)
                        .unwrap_or_else(|e| e.into_inner()),
                );
                continue;
            }
            drop(g);
            let _held = self.dispatch.lock().unwrap_or_else(|e| e.into_inner());
            self.pass(frames);
        }
        self.lock().stopped = true;
        self.wake.notify_all();
    }

    fn pass(&self, frames: usize) {
        let (engine_callbacks, starts) = {
            let g = self.lock();
            (g.engine_callbacks.clone(), g.pass_starts(frames))
        };
        for &cb in &engine_callbacks {
            // SAFETY: a registered engine callback stays live until `UnregisterForCallbacks`, which
            // waits for the `dispatch` lock this pass runs under (`mix`); slot 0 is
            // OnProcessingPassStart.
            unsafe { call0(cb, 0) };
        }
        for (cb, bytes) in starts {
            // SAFETY: a live voice's callback (`DestroyVoice` waits for `dispatch` too); slot 0 is
            // OnVoiceProcessingPassStart(bytes).
            unsafe { call_u32(cb, 0, bytes) };
        }
        let buffer_starts = self.lock().buffer_starts();
        for event in buffer_starts {
            // SAFETY: as above, callbacks of voices that cannot be destroyed while this pass holds
            // `dispatch`.
            unsafe { dispatch(event) };
        }
        let mut events = Vec::new();
        let ends = {
            let mut g = self.lock();
            events.extend(g.flushed.drain(..).map(|(_, e)| e));
            let ends = g.running_callbacks();
            if let Some(out) = g.render(frames, &mut events)
                && let Some(sink) = &g.sink
            {
                sink.write_f32(&out);
            }
            ends
        };
        for event in events {
            // SAFETY: as above, callbacks of voices that cannot be destroyed while this pass holds
            // `dispatch`.
            unsafe { dispatch(event) };
        }
        for cb in ends {
            // SAFETY: as above, a live voice's callback; slot 1 is OnVoiceProcessingPassEnd.
            unsafe { call0(cb, 1) };
        }
        for &cb in &engine_callbacks {
            // SAFETY: as above, a registered engine callback; slot 1 is OnProcessingPassEnd.
            unsafe { call0(cb, 1) };
        }
    }

    fn open_sink(self: &Arc<Self>, channels: u32, rate: u32) -> Result<AudioSink, HRESULT> {
        let quantum = rate * QUANTUM_MS / 1000;
        let spec = AudioSpec {
            sample_rate: rate,
            channels: channels as u16,
            channel_mask: super::speakers::mask_for(channels as u16),
            format: SampleFormat::F32,
            period_frames: quantum,
            buffer_frames: quantum * 4,
            // None: the engine's own thread renders each quantum as soon as there is room, so no late
            // title write leaves the device short.
            reserve_frames: 0,
        };
        let sink = match self.backend {
            Some(kind) => AudioSink::open_with_backend_for(spec, kind, "xaudio2"),
            None => AudioSink::open_for(spec, "xaudio2"),
        }
        .map_err(|e| {
            tracing::error!(
                source = "xaudio2",
                callers = %super::sink::sink_callers(),
                "XAudio2: no audio output: {e}"
            );
            XAUDIO2_E_DEVICE_INVALIDATED
        })?;
        let weak: Weak<Engine> = Arc::downgrade(self);
        sink.set_period_callback(Some(Arc::new(move || {
            if let Some(engine) = weak.upgrade() {
                engine.wake.notify_all();
            }
        })));
        Ok(sink)
    }
}

/// Slot `index` of the vtable of the callback object at `object`.
///
/// # Safety
///
/// `object` points at a live object whose first word points at more than `index` slots.
unsafe fn slot(object: usize, index: usize) -> usize {
    // SAFETY: per this fn's contract, `object`'s first word points at more than `index` slots.
    unsafe { *(*(object as *const *const usize)).add(index) }
}

/// # Safety
///
/// As [`slot`], and slot `index` is an `extern "win64" fn(this)`.
unsafe fn call0(object: usize, index: usize) {
    // SAFETY: per this fn's contract, slot `index` of `object` is an `extern "win64" fn(this)`.
    let f: extern "win64" fn(usize) = unsafe { std::mem::transmute(slot(object, index)) };
    f(object);
}

/// # Safety
///
/// As [`slot`], and slot `index` is an `extern "win64" fn(this, u32)`.
unsafe fn call_u32(object: usize, index: usize, value: u32) {
    // SAFETY: per this fn's contract, slot `index` of `object` is an `extern "win64" fn(this,
    // u32)`.
    let f: extern "win64" fn(usize, u32) = unsafe { std::mem::transmute(slot(object, index)) };
    f(object, value);
}

/// # Safety
///
/// As [`slot`], and slot `index` is an `extern "win64" fn(this, ptr)`.
unsafe fn call_ptr(object: usize, index: usize, value: usize) {
    // SAFETY: per this fn's contract, slot `index` of `object` is an `extern "win64" fn(this,
    // ptr)`.
    let f: extern "win64" fn(usize, usize) = unsafe { std::mem::transmute(slot(object, index)) };
    f(object, value);
}

/// Calls the IXAudio2VoiceCallback method `event` names.
///
/// # Safety
///
/// The event's callback is a live IXAudio2VoiceCallback, or zero in an event whose arm
/// below skips zero (all but `PassStart`/`PassEnd`, which `pass` never dispatches).
unsafe fn dispatch(event: Event) {
    // SAFETY: each arm calls the IXAudio2VoiceCallback slot of that event (0..=5) on a callback
    // this fn's contract says is live, skipping zero where the contract allows it.
    unsafe {
        match event {
            Event::PassStart(cb, bytes) => call_u32(cb, 0, bytes),
            Event::PassEnd(cb) => call0(cb, 1),
            Event::StreamEnd(cb) if cb != 0 => call0(cb, 2),
            Event::BufferStart(cb, ctx) if cb != 0 => call_ptr(cb, 3, ctx),
            Event::BufferEnd(cb, ctx) if cb != 0 => call_ptr(cb, 4, ctx),
            Event::LoopEnd(cb, ctx) if cb != 0 => call_ptr(cb, 5, ctx),
            _ => {}
        }
    }
}

#[repr(transparent)]
struct Table<const N: usize>([*const (); N]);

// SAFETY: a `Table` is never written after it is built and holds only function addresses, so
// shared references to it may cross threads.
unsafe impl<const N: usize> Sync for Table<N> {}

/// The voice at `this`, held for the call; the table's lock is let go before the graph's is
/// taken.
fn pinned(this: *mut VoiceObject) -> Option<Live> {
    live().get(&(this as usize)).cloned()
}

fn with_voice<T>(this: *mut VoiceObject, missing: T, f: impl FnOnce(&mut Graph, u64) -> T) -> T {
    match pinned(this) {
        Some(voice) => voice.with(missing, f),
        None => missing,
    }
}

fn read_sends(g: &Graph, sends: *const VoiceSends) -> Result<Option<Vec<(u64, bool)>>, HRESULT> {
    let Some(s) = title_in(sends) else {
        return Ok(None);
    };
    let list = s.sends;
    if s.count > 0 && list.is_null() {
        let count = s.count;
        return Err(invalid(format_args!("{count} sends with no list")));
    }
    (0..s.count as usize)
        .map(|i| {
            // The title's array holds `count` send descriptors.
            let d = title_in(list.wrapping_add(i)).ok_or(E_POINTER)?;
            let to = g.id_of(d.output).ok_or_else(|| {
                invalid(format_args!("a send to a voice this engine did not make"))
            })?;
            Ok((to, d.flags & SEND_USEFILTER != 0))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn no_effects(chain: *const EffectChain) -> HRESULT {
    if title_in(chain).is_none_or(|chain| chain.count == 0) {
        return S_OK;
    }
    tracing::warn!("XAudio2: an effect chain (XAPO); effects are not run by this engine");
    refuse(REFUSED_EFFECTS);
    E_NOTIMPL
}

extern "win64" fn GetVoiceDetails(this: *mut VoiceObject, out: *mut VoiceDetails) {
    if out.is_null() {
        return;
    }
    let details = with_voice(this, VoiceDetails::default(), |g, id| {
        let v = &g.voices[&id];
        VoiceDetails {
            creation_flags: v.flags,
            active_flags: 0,
            input_channels: v.channels,
            input_sample_rate: v.rate,
        }
    });
    title_out(out, details);
}

extern "win64" fn SetOutputVoices(this: *mut VoiceObject, sends: *const VoiceSends) -> HRESULT {
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        if matches!(g.voices[&id].kind, Kind::Master { .. }) {
            return XAUDIO2_E_INVALID_CALL;
        }
        let list = match read_sends(g, sends) {
            Ok(Some(list)) => list,
            Ok(None) => match g.default_sends() {
                Ok(list) => list,
                Err(hr) => return hr,
            },
            Err(hr) => return hr,
        };
        if !g.check_sends(id, &list) {
            return invalid(format_args!(
                "SetOutputVoices: a send to itself, a cycle or a stage not after its own"
            ));
        }
        let routes = g.routes_to(g.voices[&id].channels, &list);
        if let Some(v) = g.voices.get_mut(&id) {
            v.routes = routes;
        }
        S_OK
    })
}

extern "win64" fn SetEffectChain(_: *mut VoiceObject, chain: *const EffectChain) -> HRESULT {
    no_effects(chain)
}

extern "win64" fn EnableEffect(_: *mut VoiceObject, _: u32, _: u32) -> HRESULT {
    invalid(format_args!("EnableEffect: the voice has no effects"))
}

extern "win64" fn DisableEffect(_: *mut VoiceObject, _: u32, _: u32) -> HRESULT {
    invalid(format_args!("DisableEffect: the voice has no effects"))
}

extern "win64" fn GetEffectState(_: *mut VoiceObject, _: u32, enabled: *mut i32) {
    if !enabled.is_null() {
        title_out(enabled, 0);
    }
}

extern "win64" fn SetEffectParameters(
    _: *mut VoiceObject,
    _: u32,
    _: *const c_void,
    _: u32,
    _: u32,
) -> HRESULT {
    invalid(format_args!(
        "SetEffectParameters: the voice has no effects"
    ))
}

extern "win64" fn GetEffectParameters(
    _: *mut VoiceObject,
    _: u32,
    _: *mut c_void,
    _: u32,
) -> HRESULT {
    invalid(format_args!(
        "GetEffectParameters: the voice has no effects"
    ))
}

extern "win64" fn SetFilterParameters(
    this: *mut VoiceObject,
    params: *const FilterParameters,
    set: u32,
) -> HRESULT {
    let Some(p) = title_in(params) else {
        return E_POINTER;
    };
    if !Filter::valid(&p) {
        let (kind, frequency, one_over_q) = (p.kind, p.frequency, p.one_over_q);
        return invalid(format_args!(
            "filter type {kind}, frequency {frequency}, 1/Q {one_over_q} out of range"
        ));
    }
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        if g.voices[&id].filter.is_none() {
            return XAUDIO2_E_INVALID_CALL;
        }
        g.defer(
            set,
            Box::new(move |g| {
                if let Some(f) = g.voices.get_mut(&id).and_then(|v| v.filter.as_mut()) {
                    f.params = p;
                }
            }),
        );
        S_OK
    })
}

extern "win64" fn GetFilterParameters(this: *mut VoiceObject, out: *mut FilterParameters) {
    if out.is_null() {
        return;
    }
    if let Some(p) = with_voice(this, None, |g, id| {
        g.voices[&id].filter.as_ref().map(|f| f.params)
    }) {
        title_out(out, p);
    }
}

fn route_index(g: &Graph, id: u64, dest: *mut VoiceObject) -> Option<usize> {
    let routes = &g.voices[&id].routes;
    if dest.is_null() {
        return (routes.len() == 1).then_some(0);
    }
    let to = g.id_of(dest)?;
    routes.iter().position(|r| r.to == to)
}

extern "win64" fn SetOutputFilterParameters(
    this: *mut VoiceObject,
    dest: *mut VoiceObject,
    params: *const FilterParameters,
    set: u32,
) -> HRESULT {
    let Some(p) = title_in(params) else {
        return E_POINTER;
    };
    if !Filter::valid(&p) {
        let (kind, frequency, one_over_q) = (p.kind, p.frequency, p.one_over_q);
        return invalid(format_args!(
            "filter type {kind}, frequency {frequency}, 1/Q {one_over_q} out of range"
        ));
    }
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        let Some(r) = route_index(g, id, dest) else {
            return invalid(format_args!("a voice that is not one of its sends"));
        };
        if g.voices[&id].routes[r].filter.is_none() {
            return XAUDIO2_E_INVALID_CALL;
        }
        g.defer(
            set,
            Box::new(move |g| {
                if let Some(f) = g
                    .voices
                    .get_mut(&id)
                    .and_then(|v| v.routes.get_mut(r)?.filter.as_mut())
                {
                    f.params = p;
                }
            }),
        );
        S_OK
    })
}

extern "win64" fn GetOutputFilterParameters(
    this: *mut VoiceObject,
    dest: *mut VoiceObject,
    out: *mut FilterParameters,
) {
    if out.is_null() {
        return;
    }
    let found = with_voice(this, None, |g, id| {
        let r = route_index(g, id, dest)?;
        g.voices[&id].routes[r].filter.as_ref().map(|f| f.params)
    });
    if let Some(p) = found {
        title_out(out, p);
    }
}

extern "win64" fn SetVolume(this: *mut VoiceObject, volume: f32, set: u32) -> HRESULT {
    if !(-MAX_VOLUME..=MAX_VOLUME).contains(&volume) {
        return invalid(format_args!("SetVolume: {volume} out of range"));
    }
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        g.defer(
            set,
            Box::new(move |g| {
                if let Some(v) = g.voices.get_mut(&id) {
                    v.volume = volume;
                }
            }),
        );
        S_OK
    })
}

extern "win64" fn GetVolume(this: *mut VoiceObject, out: *mut f32) {
    if !out.is_null() {
        let volume = with_voice(this, 0.0, |g, id| g.voices[&id].volume);
        title_out(out, volume);
    }
}

extern "win64" fn SetChannelVolumes(
    this: *mut VoiceObject,
    channels: u32,
    volumes: *const f32,
    set: u32,
) -> HRESULT {
    if volumes.is_null() {
        return E_POINTER;
    }
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        if g.voices[&id].channels != channels {
            return invalid(format_args!(
                "SetChannelVolumes: {channels} channels for a voice of {}",
                g.voices[&id].channels
            ));
        }
        let Some(list) = title_array(volumes, channels as usize) else {
            return E_POINTER;
        };
        if list.iter().any(|v| !(-MAX_VOLUME..=MAX_VOLUME).contains(v)) {
            return invalid(format_args!("SetChannelVolumes: a volume out of range"));
        }
        g.defer(
            set,
            Box::new(move |g| {
                if let Some(v) = g.voices.get_mut(&id) {
                    v.channel_volumes = list;
                }
            }),
        );
        S_OK
    })
}

extern "win64" fn GetChannelVolumes(this: *mut VoiceObject, channels: u32, out: *mut f32) {
    if out.is_null() {
        return;
    }
    with_voice(this, (), |g, id| {
        let v = &g.voices[&id];
        if v.channels == channels {
            title_out_array(out, &v.channel_volumes);
        }
    });
}

extern "win64" fn SetOutputMatrix(
    this: *mut VoiceObject,
    dest: *mut VoiceObject,
    src_channels: u32,
    dst_channels: u32,
    levels: *const f32,
    set: u32,
) -> HRESULT {
    if levels.is_null() {
        return E_POINTER;
    }
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        let Some(r) = route_index(g, id, dest) else {
            return invalid(format_args!("a voice that is not one of its sends"));
        };
        let to = g.voices[&id].routes[r].to;
        if g.voices[&id].channels != src_channels || g.voices[&to].channels != dst_channels {
            return invalid(format_args!(
                "SetOutputMatrix: {src_channels}x{dst_channels} for voices of {} and {} channels",
                g.voices[&id].channels, g.voices[&to].channels
            ));
        }
        let n = (src_channels * dst_channels) as usize;
        let Some(matrix) = title_array(levels, n) else {
            return E_POINTER;
        };
        if matrix
            .iter()
            .any(|v| !(-MAX_VOLUME..=MAX_VOLUME).contains(v))
        {
            return invalid(format_args!("SetOutputMatrix: a level out of range"));
        }
        g.defer(
            set,
            Box::new(move |g| {
                if let Some(route) = g
                    .voices
                    .get_mut(&id)
                    .and_then(|v| v.routes.iter_mut().find(|r| r.to == to))
                {
                    route.matrix = matrix;
                }
            }),
        );
        S_OK
    })
}

extern "win64" fn GetOutputMatrix(
    this: *mut VoiceObject,
    dest: *mut VoiceObject,
    src_channels: u32,
    dst_channels: u32,
    out: *mut f32,
) {
    if out.is_null() {
        return;
    }
    with_voice(this, (), |g, id| {
        let Some(r) = route_index(g, id, dest) else {
            return;
        };
        let m = &g.voices[&id].routes[r].matrix;
        if m.len() == (src_channels * dst_channels) as usize {
            title_out_array(out, m);
        }
    });
}

extern "win64" fn DestroyVoice(this: *mut VoiceObject) {
    // `_object` keeps the address this voice's until the destroy returns.
    let Some(Live { _object, engine, id }) = pinned(this) else {
        return;
    };
    engine.quiet(|| {
        let mut g = engine.lock();
        // Destroyed by another call since it was looked up.
        if !g.voices.contains_key(&id) {
            return;
        }
        if g.voices
            .values()
            .any(|v| v.routes.iter().any(|r| r.to == id))
        {
            tracing::warn!("XAudio2: DestroyVoice on a voice others still send to; kept");
            return;
        }
        g.flushed.retain(|&(voice, _)| voice != id);
        g.voices.remove(&id);
        g.objects.remove(&(this as usize));
        if g.master == Some(id) {
            g.master = None;
            g.sink = None;
        }
        live().remove(&(this as usize));
    });
}

extern "win64" fn Start(this: *mut VoiceObject, _flags: u32, set: u32) -> HRESULT {
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        g.defer(
            set,
            Box::new(move |g| {
                if let Some(s) = g.source(id) {
                    s.running = true;
                }
            }),
        );
        S_OK
    })
}

extern "win64" fn Stop(this: *mut VoiceObject, _flags: u32, set: u32) -> HRESULT {
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        g.defer(
            set,
            Box::new(move |g| {
                if let Some(s) = g.source(id) {
                    s.running = false;
                }
            }),
        );
        S_OK
    })
}

extern "win64" fn SubmitSourceBuffer(
    this: *mut VoiceObject,
    buffer: *const Buffer,
    wma: *const c_void,
) -> HRESULT {
    if buffer.is_null() {
        return XAUDIO2_E_INVALID_CALL;
    }
    if !wma.is_null() {
        tracing::warn!("XAudio2: a WMA buffer; this engine decodes PCM and float only");
        refuse(REFUSED_WMA);
        return E_INVALIDARG;
    }
    let Some(buffer) = title_in(buffer) else {
        return XAUDIO2_E_INVALID_CALL;
    };
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| g.submit(id, &buffer))
}

extern "win64" fn FlushSourceBuffers(this: *mut VoiceObject) -> HRESULT {
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| g.flush(id))
}

extern "win64" fn Discontinuity(this: *mut VoiceObject) -> HRESULT {
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        if let Some(last) = g.source(id).and_then(|s| s.queue.back_mut()) {
            last.flags |= END_OF_STREAM;
        }
        S_OK
    })
}

extern "win64" fn ExitLoop(this: *mut VoiceObject, set: u32) -> HRESULT {
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        g.defer(
            set,
            Box::new(move |g| {
                if let Some(q) = g.source(id).and_then(|s| s.queue.front_mut()) {
                    q.loops = 0;
                }
            }),
        );
        S_OK
    })
}

extern "win64" fn GetState(this: *mut VoiceObject, out: *mut VoiceState, flags: u32) {
    if out.is_null() {
        return;
    }
    let mut state = with_voice(this, VoiceState::default(), |g, id| g.state(id));
    if flags & VOICE_NOSAMPLESPLAYED != 0 {
        state.samples_played = 0;
    }
    title_out(out, state);
}

extern "win64" fn SetFrequencyRatio(this: *mut VoiceObject, ratio: f32, set: u32) -> HRESULT {
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        let flags = g.voices[&id].flags;
        let Some(s) = g.source(id) else {
            return XAUDIO2_E_INVALID_CALL;
        };
        if flags & VOICE_NOPITCH != 0 {
            return XAUDIO2_E_INVALID_CALL;
        }
        let ratio = ratio.clamp(MIN_RATIO, s.max_ratio);
        g.defer(
            set,
            Box::new(move |g| {
                if let Some(s) = g.source(id) {
                    s.ratio = ratio;
                }
            }),
        );
        S_OK
    })
}

extern "win64" fn GetFrequencyRatio(this: *mut VoiceObject, out: *mut f32) {
    if !out.is_null() {
        let ratio = with_voice(this, 1.0, |g, id| g.source(id).map_or(1.0, |s| s.ratio));
        title_out(out, ratio);
    }
}

extern "win64" fn SetSourceSampleRate(this: *mut VoiceObject, rate: u32) -> HRESULT {
    if !(MIN_RATE..=MAX_RATE).contains(&rate) {
        return invalid(format_args!("SetSourceSampleRate: {rate} Hz out of range"));
    }
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        let Some(s) = g.source(id) else {
            return XAUDIO2_E_INVALID_CALL;
        };
        if !s.queue.is_empty() {
            return XAUDIO2_E_INVALID_CALL;
        }
        s.format.rate = rate;
        if let Some(v) = g.voices.get_mut(&id) {
            v.rate = rate;
        }
        S_OK
    })
}

extern "win64" fn GetChannelMask(this: *mut VoiceObject, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    with_voice(this, XAUDIO2_E_INVALID_CALL, |g, id| {
        match g.voices[&id].kind {
            Kind::Master { mask } => {
                title_out(out, mask);
                S_OK
            }
            _ => XAUDIO2_E_INVALID_CALL,
        }
    })
}

const VOICE_METHODS: [*const (); 19] = [
    GetVoiceDetails as *const (),
    SetOutputVoices as *const (),
    SetEffectChain as *const (),
    EnableEffect as *const (),
    DisableEffect as *const (),
    GetEffectState as *const (),
    SetEffectParameters as *const (),
    GetEffectParameters as *const (),
    SetFilterParameters as *const (),
    GetFilterParameters as *const (),
    SetOutputFilterParameters as *const (),
    GetOutputFilterParameters as *const (),
    SetVolume as *const (),
    GetVolume as *const (),
    SetChannelVolumes as *const (),
    GetChannelVolumes as *const (),
    SetOutputMatrix as *const (),
    GetOutputMatrix as *const (),
    DestroyVoice as *const (),
];

const fn extend<const N: usize>(tail: &[*const ()]) -> [*const (); N] {
    let mut out = [ptr::null(); N];
    let mut i = 0;
    while i < VOICE_METHODS.len() {
        out[i] = VOICE_METHODS[i];
        i += 1;
    }
    let mut j = 0;
    while j < tail.len() {
        out[i + j] = tail[j];
        j += 1;
    }
    out
}

static SOURCE_VTBL: Table<29> = Table(extend(&[
    Start as *const (),
    Stop as *const (),
    SubmitSourceBuffer as *const (),
    FlushSourceBuffers as *const (),
    Discontinuity as *const (),
    ExitLoop as *const (),
    GetState as *const (),
    SetFrequencyRatio as *const (),
    GetFrequencyRatio as *const (),
    SetSourceSampleRate as *const (),
]));
static SUBMIX_VTBL: Table<19> = Table(extend(&[]));
static MASTER_VTBL: Table<20> = Table(extend(&[GetChannelMask as *const ()]));

fn new_voice(vtable: &'static [*const ()]) -> Arc<VoiceObject> {
    Arc::new(VoiceObject {
        vtable: vtable.as_ptr() as usize,
    })
}

/// Hands `voice`, already in the graph as `id`, to the title: from now on calls on it are
/// answered.
fn publish(engine: &Arc<Engine>, voice: Arc<VoiceObject>, id: u64) -> *mut VoiceObject {
    let at = Arc::as_ptr(&voice).cast_mut();
    let engine = Arc::clone(engine);
    live().insert(at as usize, Live { _object: voice, engine, id });
    at
}

fn engine(this: *mut XAudio2) -> Option<Arc<Engine>> {
    engines()
        .get(&(this as usize))
        .map(|(xaudio2, _)| Arc::clone(&xaudio2.engine))
}

extern "win64" fn QueryInterface(
    this: *mut XAudio2,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let Some(iid) = title_in(riid) else {
        return E_POINTER;
    };
    if iid != IID_IUNKNOWN && iid != IID_IXAUDIO2 {
        super::wasapi::refused("IXAudio2::QueryInterface", &iid);
        title_out(out, ptr::null_mut());
        return E_NOINTERFACE;
    }
    if AddRef(this) == 0 {
        title_out(out, ptr::null_mut());
        return E_POINTER;
    }
    title_out(out, this.cast())
}

extern "win64" fn AddRef(this: *mut XAudio2) -> u32 {
    engines().get_mut(&(this as usize)).map_or(0, |(_, refs)| {
        *refs += 1;
        *refs
    })
}

extern "win64" fn Release(this: *mut XAudio2) -> u32 {
    let engine = {
        let mut engines = engines();
        let Some((_, refs)) = engines.get_mut(&(this as usize)) else {
            return 0;
        };
        *refs -= 1;
        if *refs > 0 {
            return *refs;
        }
        let Some((xaudio2, _)) = engines.remove(&(this as usize)) else {
            return 0;
        };
        Arc::clone(&xaudio2.engine)
    };
    let mut g = engine.lock();
    g.quit = true;
    engine.wake.notify_all();
    if !ON_MIXER.with(Cell::get) {
        while !g.stopped {
            g = engine.wake.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
    g.sink = None;
    0
}

extern "win64" fn RegisterForCallbacks(this: *mut XAudio2, callback: *mut c_void) -> HRESULT {
    if callback.is_null() {
        return invalid(format_args!("RegisterForCallbacks: no callback"));
    }
    let Some(engine) = engine(this) else {
        return XAUDIO2_E_INVALID_CALL;
    };
    let mut g = engine.lock();
    if !g.engine_callbacks.contains(&(callback as usize)) {
        g.engine_callbacks.push(callback as usize);
    }
    S_OK
}

extern "win64" fn UnregisterForCallbacks(this: *mut XAudio2, callback: *mut c_void) {
    let Some(engine) = engine(this) else {
        return;
    };
    engine.quiet(|| {
        engine
            .lock()
            .engine_callbacks
            .retain(|&c| c != callback as usize)
    });
}

extern "win64" fn CreateSourceVoice(
    this: *mut XAudio2,
    out: *mut *mut VoiceObject,
    format: *const WaveFormatEx,
    flags: u32,
    max_ratio: f32,
    callback: *mut c_void,
    sends: *const VoiceSends,
    effects: *const EffectChain,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    title_out(out, ptr::null_mut());
    let format = match Format::read(format) {
        Ok(f) => f,
        Err(hr) => return hr,
    };
    let hr = no_effects(effects);
    if hr != S_OK {
        return hr;
    }
    let Some(engine) = engine(this) else {
        return XAUDIO2_E_INVALID_CALL;
    };
    let mut g = engine.lock();
    let list = match read_sends(&g, sends) {
        Ok(list) => list,
        Err(hr) => return hr,
    };
    if list.as_ref().is_some_and(|l| !g.check_sends(0, l)) {
        return invalid(format_args!(
            "CreateSourceVoice: a send to a stage it cannot reach"
        ));
    }
    let max_ratio = if flags & (VOICE_NOPITCH | VOICE_NOSRC) != 0 {
        1.0
    } else {
        max_ratio
    };
    let voice = new_voice(&SOURCE_VTBL.0);
    match g.add_source(
        Arc::as_ptr(&voice) as usize,
        format,
        flags,
        max_ratio,
        callback as usize,
        list,
    ) {
        Ok(id) => {
            title_out(out, publish(&engine, voice, id));
            S_OK
        }
        Err(hr) => hr,
    }
}

extern "win64" fn CreateSubmixVoice(
    this: *mut XAudio2,
    out: *mut *mut VoiceObject,
    channels: u32,
    rate: u32,
    flags: u32,
    stage: u32,
    sends: *const VoiceSends,
    effects: *const EffectChain,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    title_out(out, ptr::null_mut());
    if !(1..=MAX_CHANNELS).contains(&channels) || !(MIN_RATE..=MAX_RATE).contains(&rate) {
        return invalid(format_args!(
            "CreateSubmixVoice: {channels} channels at {rate} Hz out of range"
        ));
    }
    let hr = no_effects(effects);
    if hr != S_OK {
        return hr;
    }
    let Some(engine) = engine(this) else {
        return XAUDIO2_E_INVALID_CALL;
    };
    let mut g = engine.lock();
    let list = match read_sends(&g, sends) {
        Ok(list) => list,
        Err(hr) => return hr,
    };
    let voice = new_voice(&SUBMIX_VTBL.0);
    match g.add_submix(Arc::as_ptr(&voice) as usize, channels, rate, flags, stage, None) {
        Ok(id) => {
            if let Some(list) = list {
                if !g.check_sends(id, &list) {
                    g.voices.remove(&id);
                    g.objects.remove(&(Arc::as_ptr(&voice) as usize));
                    return invalid(format_args!(
                        "CreateSubmixVoice: a send to itself, a cycle or a stage not after its own"
                    ));
                }
                let routes = g.routes_to(channels, &list);
                if let Some(v) = g.voices.get_mut(&id) {
                    v.routes = routes;
                }
            }
            title_out(out, publish(&engine, voice, id));
            S_OK
        }
        Err(hr) => hr,
    }
}

extern "win64" fn CreateMasteringVoice(
    this: *mut XAudio2,
    out: *mut *mut VoiceObject,
    channels: u32,
    rate: u32,
    _flags: u32,
    _device: *const u16,
    effects: *const EffectChain,
    _category: u32,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    title_out(out, ptr::null_mut());
    // XAUDIO2_DEFAULT_CHANNELS: the device's own, the layout WASAPI's mix format reports, so both sinks share one
    // native stream.
    let channels = if channels == 0 {
        u32::from(super::speakers::layout().channels)
    } else {
        channels
    };
    let rate = if rate == 0 { DEFAULT_RATE } else { rate };
    if channels > MAX_MASTER_CHANNELS || !(MIN_RATE..=MAX_RATE).contains(&rate) {
        return invalid(format_args!(
            "CreateMasteringVoice: {channels} channels at {rate} Hz, the most is {MAX_MASTER_CHANNELS}"
        ));
    }
    let hr = no_effects(effects);
    if hr != S_OK {
        return hr;
    }
    let Some(engine) = engine(this) else {
        return XAUDIO2_E_INVALID_CALL;
    };
    if engine.lock().master.is_some() {
        return XAUDIO2_E_INVALID_CALL;
    }
    let sink = match engine.open_sink(channels, rate) {
        Ok(sink) => sink,
        Err(hr) => return hr,
    };
    let mut g = engine.lock();
    if g.master.is_some() {
        return XAUDIO2_E_INVALID_CALL;
    }
    if g.running {
        sink.start();
    }
    g.sink = Some(sink);
    let voice = new_voice(&MASTER_VTBL.0);
    let id = g.add_master(Arc::as_ptr(&voice) as usize, channels, rate);
    engine.wake.notify_all();
    title_out(out, publish(&engine, voice, id));
    S_OK
}

extern "win64" fn StartEngine(this: *mut XAudio2) -> HRESULT {
    let Some(engine) = engine(this) else {
        return XAUDIO2_E_INVALID_CALL;
    };
    let mut g = engine.lock();
    g.running = true;
    if let Some(sink) = &g.sink {
        sink.start();
    }
    engine.wake.notify_all();
    S_OK
}

extern "win64" fn StopEngine(this: *mut XAudio2) {
    let Some(engine) = engine(this) else {
        return;
    };
    engine.quiet(|| {
        let mut g = engine.lock();
        g.running = false;
        if let Some(sink) = &g.sink {
            sink.stop();
        }
    });
}

extern "win64" fn CommitChanges(this: *mut XAudio2, set: u32) -> HRESULT {
    let Some(engine) = engine(this) else {
        return XAUDIO2_E_INVALID_CALL;
    };
    engine.lock().commit(set);
    S_OK
}

extern "win64" fn GetPerformanceData(this: *mut XAudio2, out: *mut PerformanceData) {
    if out.is_null() {
        return;
    }
    let Some(engine) = engine(this) else {
        return;
    };
    let g = engine.lock();
    let mut data = PerformanceData::default();
    for v in g.voices.values() {
        match &v.kind {
            Kind::Source(s) => {
                data.total_source_voices += 1;
                data.active_source_voices += u32::from(s.running);
            }
            Kind::Submix { .. } => data.active_submix_voices += 1,
            Kind::Master { .. } => {}
        }
    }
    if let Some(sink) = &g.sink {
        let stats = sink.stats();
        data.latency_samples = stats.padding_frames;
        data.glitches = stats.underruns.min(u64::from(u32::MAX)) as u32;
    }
    title_out(out, data);
}

extern "win64" fn SetDebugConfiguration(_: *mut XAudio2, _: *const c_void, _: *mut c_void) {}

static ENGINE_VTBL: Table<13> = Table([
    QueryInterface as *const (),
    AddRef as *const (),
    Release as *const (),
    RegisterForCallbacks as *const (),
    UnregisterForCallbacks as *const (),
    CreateSourceVoice as *const (),
    CreateSubmixVoice as *const (),
    CreateMasteringVoice as *const (),
    StartEngine as *const (),
    StopEngine as *const (),
    CommitChanges as *const (),
    GetPerformanceData as *const (),
    SetDebugConfiguration as *const (),
]);

/// # Safety
///
/// `engine` is an `Arc<Engine>` from `Arc::into_raw` whose count this thread now owns.
unsafe extern "win64" fn mixer_main(engine: *mut c_void) -> u32 {
    // SAFETY: per this fn's contract, `engine` is an `Arc::into_raw` this thread alone owns.
    let engine = unsafe { Arc::from_raw(engine as *const Engine) };
    engine.mix();
    0
}

unsafe fn create(backend: Option<SinkBackend>, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let engine = Arc::new(Engine {
        graph: Mutex::new(Graph {
            running: true,
            ..Graph::default()
        }),
        wake: Condvar::new(),
        dispatch: Mutex::new(()),
        backend,
    });
    let param = Arc::into_raw(Arc::clone(&engine)) as *mut c_void;
    // SAFETY: `mixer_main` is a win64 thread entry that takes ownership of `param`, an
    // `Arc::into_raw` nothing else uses; the thread id pointer is null.
    let thread = unsafe {
        pengvin_win32::thread::CreateThread(
            ptr::null(),
            0,
            Some(mixer_main),
            param,
            0,
            ptr::null_mut(),
        )
    };
    if thread.is_null() {
        // SAFETY: no thread was made, so `param` (an `Arc::into_raw`) was never taken: reclaim it
        // here.
        drop(unsafe { Arc::from_raw(param as *const Engine) });
        tracing::error!("XAudio2: no thread to mix on");
        return XAUDIO2_E_DEVICE_INVALIDATED;
    }
    pengvin_win32::sync::CloseHandle(thread);
    let xaudio2 = Arc::new(XAudio2 {
        vtable: ENGINE_VTBL.0.as_ptr() as usize,
        engine,
    });
    let at = Arc::as_ptr(&xaudio2).cast_mut();
    engines().insert(at as usize, (xaudio2, 1));
    title_out(out, at.cast())
}

unsafe extern "win64" fn xaudio2_create(out: *mut *mut c_void, flags: u32, processor: u32) -> HRESULT {
    tracing::info!(
        flags = format_args!("{flags:#x}"),
        processor,
        "XAudio2Create: native engine over the audio sink"
    );
    super::census::xaudio2_create(flags);
    unsafe { create(None, out) }
}

pub fn register() {
    unsafe { pengvin_win32::xaudio2::register_create(xaudio2_create) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm16(samples: &'static [i16]) -> Buffer {
        Buffer {
            flags: 0,
            audio_bytes: (samples.len() * 2) as u32,
            audio_data: samples.as_ptr().cast(),
            play_begin: 0,
            play_length: 0,
            loop_begin: 0,
            loop_length: 0,
            loop_count: 0,
            context: 0x77 as *mut c_void,
        }
    }

    fn graph(source: Format) -> (Graph, u64) {
        let mut g = Graph::default();
        g.add_master(1, 2, 48_000);
        let id = g.add_source(2, source, 0, 2.0, 0, None).unwrap();
        g.source(id).unwrap().running = true;
        (g, id)
    }

    fn q(v: i16) -> f32 {
        f32::from(v) / 32_768.0
    }

    #[test]
    fn a_flush_after_stop_drops_the_buffer_that_started_and_ends_every_one_next_pass() {
        static SAMPLES: [i16; 960] = [256; 960];
        let (mut g, id) = graph(Format::pcm16(2, 48_000));
        g.source(id).unwrap().callback = 0x40;
        assert_eq!(g.submit(id, &pcm16(&SAMPLES)), S_OK);
        assert_eq!(g.submit(id, &pcm16(&SAMPLES)), S_OK);
        let mut events = Vec::new();
        g.render(16, &mut events);
        assert!(g.source(id).unwrap().queue[0].started);

        g.source(id).unwrap().running = false;
        assert_eq!(g.flush(id), S_OK);
        assert!(
            g.source(id).unwrap().queue.is_empty(),
            "BuffersQueued 0 after Stop and Flush"
        );
        let ends: Vec<Event> = g.flushed.drain(..).map(|(_, e)| e).collect();
        assert_eq!(
            ends,
            [Event::BufferEnd(0x40, 0x77), Event::BufferEnd(0x40, 0x77)]
        );

        let (mut g, id) = graph(Format::pcm16(2, 48_000));
        g.source(id).unwrap().callback = 0x40;
        assert_eq!(g.submit(id, &pcm16(&SAMPLES)), S_OK);
        assert_eq!(g.submit(id, &pcm16(&SAMPLES)), S_OK);
        g.render(16, &mut Vec::new());
        assert_eq!(g.flush(id), S_OK);
        assert_eq!(
            g.source(id).unwrap().queue.len(),
            1,
            "a running voice keeps the buffer it plays"
        );
        assert_eq!(g.flushed.len(), 1);
    }

    #[test]
    fn a_stereo_buffer_at_the_master_rate_comes_out_as_it_went_in() {
        static SAMPLES: [i16; 8] = [100, -100, 200, -200, 300, -300, 400, -400];
        let (mut g, id) = graph(Format::pcm16(2, 48_000));
        assert_eq!(g.submit(id, &pcm16(&SAMPLES)), S_OK);
        let mut events = Vec::new();
        let out = g.render(6, &mut events).unwrap();
        let expected: Vec<f32> = SAMPLES.iter().map(|&v| q(v)).chain([0.0; 4]).collect();
        assert_eq!(out, expected);
        assert_eq!(
            events,
            vec![Event::BufferStart(0, 0x77), Event::BufferEnd(0, 0x77)]
        );
        let state = g.state(id);
        assert_eq!((state.buffers_queued, { state.samples_played }), (0, 4));
    }

    #[test]
    fn a_looped_buffer_plays_its_loop_count_more_times_then_ends_once() {
        static SAMPLES: [i16; 2] = [1000, 2000];
        let mut g = Graph::default();
        g.add_master(1, 1, 48_000);
        let id = g
            .add_source(2, Format::pcm16(1, 48_000), 0, 2.0, 0, None)
            .unwrap();
        g.source(id).unwrap().running = true;
        let buffer = Buffer {
            loop_count: 2,
            ..pcm16(&SAMPLES)
        };
        assert_eq!(g.submit(id, &buffer), S_OK);
        let mut events = Vec::new();
        let out = g.render(7, &mut events).unwrap();
        let (a, b) = (q(1000), q(2000));
        assert_eq!(out, vec![a, b, a, b, a, b, 0.0]);
        let loops = events
            .iter()
            .filter(|e| matches!(e, Event::LoopEnd(..)))
            .count();
        let ends = events
            .iter()
            .filter(|e| matches!(e, Event::BufferEnd(..)))
            .count();
        assert_eq!((loops, ends), (2, 1));
    }

    #[test]
    fn a_half_rate_mono_source_is_interpolated_and_reaches_both_master_channels() {
        static SAMPLES: [i16; 3] = [0, 16_384, 0];
        let (mut g, id) = graph(Format::pcm16(1, 24_000));
        assert_eq!(g.submit(id, &pcm16(&SAMPLES)), S_OK);
        let out = g.render(4, &mut Vec::new()).unwrap();
        let left: Vec<f32> = out.chunks(2).map(|f| f[0]).collect();
        let right: Vec<f32> = out.chunks(2).map(|f| f[1]).collect();
        assert_eq!(left, vec![0.0, 0.25, 0.5, 0.25]);
        assert_eq!(left, right);
    }

    #[test]
    fn a_five_one_source_on_a_stereo_master_keeps_its_centre_at_windows_levels() {
        static SAMPLES: [i16; 6] = [0, 0, 16_384, 0, 0, 0];
        let (mut g, id) = graph(Format::pcm16(6, 48_000));
        assert_eq!(g.submit(id, &pcm16(&SAMPLES)), S_OK);
        let out = g.render(1, &mut Vec::new()).unwrap();
        assert!((out[0] - 0.5 * 0.208_181_81).abs() < 1e-6, "{out:?}");
        assert_eq!(out[0], out[1]);

        let m = default_matrix(6, 2);
        let (left, right) = m.split_at(6);
        assert!((left.iter().sum::<f32>() - 1.0).abs() < 1e-6, "{left:?}");
        assert_eq!(left[0], 0.294_545_44);
        assert_eq!((left[1], right[0]), (0.0, 0.0));
        assert_eq!((left[4], left[5]), (right[5], right[4]));
        assert_eq!(default_matrix(2, 2), [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(default_matrix(10, 10).len(), 100);
    }

    #[test]
    fn a_buffer_is_told_started_before_the_pass_reads_it() {
        static SAMPLES: [i16; 4] = [256; 4];
        let (mut g, id) = graph(Format::pcm16(2, 48_000));
        g.source(id).unwrap().callback = 0x40;
        assert_eq!(g.submit(id, &pcm16(&SAMPLES)), S_OK);
        assert_eq!(g.buffer_starts(), [Event::BufferStart(0x40, 0x77)]);
        assert_eq!(g.buffer_starts(), []);
        let mut events = Vec::new();
        g.render(4, &mut events);
        assert!(
            !events.contains(&Event::BufferStart(0x40, 0x77)),
            "{events:?}"
        );
        assert!(events.contains(&Event::BufferEnd(0x40, 0x77)), "{events:?}");
    }

    #[test]
    fn a_change_in_an_operation_set_waits_for_its_commit() {
        static SAMPLES: [i16; 2] = [16_384, 16_384];
        let mut g = Graph::default();
        g.add_master(1, 1, 48_000);
        let id = g
            .add_source(2, Format::pcm16(1, 48_000), 0, 2.0, 0, None)
            .unwrap();
        g.source(id).unwrap().running = true;
        g.defer(
            5,
            Box::new(move |g| g.voices.get_mut(&id).unwrap().volume = 0.5),
        );
        assert_eq!(g.submit(id, &pcm16(&SAMPLES)), S_OK);
        assert_eq!(g.render(1, &mut Vec::new()).unwrap(), vec![0.5]);
        g.commit(7);
        assert_eq!(g.render(1, &mut Vec::new()).unwrap(), vec![0.5]);
        g.commit(5);
        assert_eq!(g.voices[&id].volume, 0.5);
    }

    /// A callback count the test thread can wait on.
    struct Count(pengvin_probe::Mutex<usize>, pengvin_probe::Condvar);

    impl Count {
        const fn new() -> Self {
            Count(pengvin_probe::Mutex::new(0), pengvin_probe::Condvar::new())
        }

        fn add(&self) {
            *self.0.lock().unwrap() += 1;
            self.1.notify_all();
        }

        fn get(&self) -> usize {
            *self.0.lock().unwrap()
        }

        fn wait_for(&self, n: usize) -> usize {
            let count = self.0.lock().unwrap();
            *self.1.wait_timeout_while(count, Duration::from_secs(5), |c| *c < n).unwrap().0
        }
    }

    static BUFFER_ENDS: Count = Count::new();
    static PASS_STARTS: Count = Count::new();

    extern "win64" fn on_pass_start(_: usize, _: u32) {
        PASS_STARTS.add();
    }
    extern "win64" fn ignore(_: usize) {}
    extern "win64" fn ignore_context(_: usize, _: usize) {}
    extern "win64" fn on_buffer_end(_: usize, context: usize) {
        assert_eq!(context, 0x77);
        BUFFER_ENDS.add();
    }
    extern "win64" fn on_error(_: usize, _: usize, _: HRESULT) {}

    static CALLBACK_VTBL: Table<7> = Table([
        on_pass_start as *const (),
        ignore as *const (),
        ignore as *const (),
        ignore_context as *const (),
        on_buffer_end as *const (),
        ignore_context as *const (),
        on_error as *const (),
    ]);

    /// A callback object: its first word is the address of its vtable (`Table` is transparent).
    struct Callback {
        _vtable: &'static Table<7>,
    }
    static CALLBACK: Callback = Callback {
        _vtable: &CALLBACK_VTBL,
    };

    /// The vtable the title finds at `object`, as the registries record it.
    fn vtable(object: *mut c_void) -> usize {
        let at = object as usize;
        engines()
            .get(&at)
            .map(|(xaudio2, _)| xaudio2.vtable)
            .or_else(|| live().get(&at).map(|voice| voice._object.vtable))
            .expect("a live engine or voice")
    }

    /// Checks that slot `index` of `object`'s vtable, `table`, is `f`, which the test then calls.
    fn assert_slot(object: *mut c_void, table: &[*const ()], index: usize, f: *const ()) {
        assert_eq!(vtable(object), table.as_ptr() as usize);
        assert_eq!(table[index], f, "slot {index}");
    }

    static DESTROYED_PASSES: Count = Count::new();
    static WITNESS_PASSES: Count = Count::new();

    extern "win64" fn on_destroyed_pass(_: usize, _: u32) {
        DESTROYED_PASSES.add();
    }

    extern "win64" fn on_witness_pass(_: usize, _: u32) {
        WITNESS_PASSES.add();
    }

    static WITNESS_VTBL: Table<7> = Table([
        on_witness_pass as *const (),
        ignore as *const (),
        ignore as *const (),
        ignore_context as *const (),
        ignore_context as *const (),
        ignore_context as *const (),
        on_error as *const (),
    ]);

    static WITNESS: Callback = Callback {
        _vtable: &WITNESS_VTBL,
    };

    static DESTROYED_VTBL: Table<7> = Table([
        on_destroyed_pass as *const (),
        ignore as *const (),
        ignore as *const (),
        ignore_context as *const (),
        ignore_context as *const (),
        ignore_context as *const (),
        on_error as *const (),
    ]);

    static DESTROYED: Callback = Callback {
        _vtable: &DESTROYED_VTBL,
    };

    #[test]
    fn a_voice_destroyed_while_the_mixer_runs_gets_no_callback_after() {
        static SAMPLES: [i16; 96_000] = [256; 96_000];
        let mut xa: *mut c_void = ptr::null_mut();
        assert_eq!(unsafe { create(Some(SinkBackend::Null), &mut xa) }, S_OK);
        let mut master = ptr::null_mut();
        assert_slot(xa, &ENGINE_VTBL.0, 7, CreateMasteringVoice as *const ());
        let create_master = |out: &mut *mut VoiceObject| {
            CreateMasteringVoice(xa.cast(), out, 0, 0, 0, ptr::null(), ptr::null(), 6)
        };
        assert_eq!(
            create_master(&mut master),
            S_OK
        );
        let format = WaveFormatEx {
            tag: WAVE_FORMAT_PCM,
            channels: 2,
            rate: 48_000,
            bytes_per_second: 192_000,
            block_align: 4,
            bits: 16,
            extra: 0,
        };
        let mut voice = ptr::null_mut();
        assert_slot(xa, &ENGINE_VTBL.0, 5, CreateSourceVoice as *const ());
        let callback = &DESTROYED as *const Callback as *const c_void;
        assert_eq!(
            CreateSourceVoice(
                xa.cast(),
                &mut voice,
                &format,
                0,
                2.0,
                callback.cast_mut(),
                ptr::null(),
                ptr::null()
            ),
            S_OK
        );
        assert_slot(voice.cast(), &SOURCE_VTBL.0, 21, SubmitSourceBuffer as *const ());
        assert_eq!(SubmitSourceBuffer(voice, &pcm16(&SAMPLES), ptr::null()), S_OK);
        assert_slot(voice.cast(), &SOURCE_VTBL.0, 19, Start as *const ());
        assert_eq!(Start(voice, 0, 0), S_OK);
        assert!(DESTROYED_PASSES.wait_for(3) >= 3, "passes ran");
        assert_slot(voice.cast(), &SOURCE_VTBL.0, 18, DestroyVoice as *const ());
        DestroyVoice(voice);
        let at_destroy = DESTROYED_PASSES.get();
        assert_eq!(Start(voice, 0, 0), XAUDIO2_E_INVALID_CALL, "a destroyed voice is refused");
        let mut witness = ptr::null_mut();
        let callback = &WITNESS as *const Callback as *const c_void;
        assert_eq!(
            CreateSourceVoice(
                xa.cast(),
                &mut witness,
                &format,
                0,
                2.0,
                callback.cast_mut(),
                ptr::null(),
                ptr::null()
            ),
            S_OK
        );
        assert_eq!(SubmitSourceBuffer(witness, &pcm16(&SAMPLES), ptr::null()), S_OK);
        assert_eq!(Start(witness, 0, 0), S_OK);
        assert!(WITNESS_PASSES.wait_for(3) >= 3, "the mixer ran on");
        assert_eq!(
            DESTROYED_PASSES.get(),
            at_destroy,
            "no callback after DestroyVoice returned"
        );
        DestroyVoice(witness);
        assert_slot(master.cast(), &MASTER_VTBL.0, 18, DestroyVoice as *const ());
        DestroyVoice(master);
        assert_slot(xa, &ENGINE_VTBL.0, 2, Release as *const ());
        assert_eq!(Release(xa.cast()), 0);
    }

    /// An engine on the null sink with its mastering voice.
    fn engine_with_master() -> (*mut c_void, *mut VoiceObject) {
        let mut xa: *mut c_void = ptr::null_mut();
        assert_eq!(unsafe { create(Some(SinkBackend::Null), &mut xa) }, S_OK);
        let mut master = ptr::null_mut();
        assert_eq!(
            CreateMasteringVoice(xa.cast(), &mut master, 0, 0, 0, ptr::null(), ptr::null(), 6),
            S_OK
        );
        (xa, master)
    }

    fn source_voice(xa: *mut c_void) -> *mut VoiceObject {
        let format = WaveFormatEx {
            tag: WAVE_FORMAT_PCM,
            channels: 2,
            rate: 48_000,
            bytes_per_second: 192_000,
            block_align: 4,
            bits: 16,
            extra: 0,
        };
        let mut voice = ptr::null_mut();
        let none = ptr::null_mut();
        assert_eq!(
            CreateSourceVoice(xa.cast(), &mut voice, &format, 0, 2.0, none, ptr::null(), ptr::null()),
            S_OK
        );
        voice
    }

    #[test]
    fn a_call_in_flight_on_a_destroyed_voice_never_reaches_a_voice_at_its_address() {
        let (xa, master) = engine_with_master();
        let v = source_voice(xa);
        // A call on `v` that has looked it up and not yet taken the graph lock.
        let pin = pinned(v).expect("a live voice");
        DestroyVoice(v);
        let more: Vec<_> = (0..8).map(|_| source_voice(xa)).collect();
        assert!(more.iter().all(|&o| o != v), "a pinned voice's address is not reused");
        // Even were another voice at its address, the call would not reach it.
        let other = pinned(more[0]).expect("a live voice").id;
        pin.engine.lock().objects.insert(v as usize, other);
        assert!(!pin.with(false, |_, _| true));
        assert_eq!(Start(v, 0, 0), XAUDIO2_E_INVALID_CALL);
        pin.engine.lock().objects.remove(&(v as usize));
        drop(pin);
        for voice in more {
            DestroyVoice(voice);
        }
        DestroyVoice(master);
        assert_eq!(Release(xa.cast()), 0);
    }

    #[test]
    fn a_second_destroy_of_a_voice_does_nothing() {
        let (xa, master) = engine_with_master();
        let v = source_voice(xa);
        let pin = pinned(v).expect("a live voice");
        DestroyVoice(v);
        let w = source_voice(xa);
        DestroyVoice(v);
        assert_eq!(Start(w, 0, 0), S_OK, "the voice made after is untouched");
        drop(pin);
        DestroyVoice(w);
        DestroyVoice(master);
        assert_eq!(Release(xa.cast()), 0);
    }

    #[test]
    fn a_released_engine_is_refused_and_takes_no_reference() {
        let mut xa: *mut c_void = ptr::null_mut();
        assert_eq!(unsafe { create(Some(SinkBackend::Null), &mut xa) }, S_OK);
        assert_eq!(Release(xa.cast()), 0);
        let mut out = ptr::without_provenance_mut::<c_void>(1);
        assert_eq!(QueryInterface(xa.cast(), &IID_IXAUDIO2, &mut out), E_POINTER);
        assert!(out.is_null());
        assert_eq!(AddRef(xa.cast()), 0);
        assert_eq!(Release(xa.cast()), 0);
        let mut master = ptr::null_mut();
        assert_eq!(
            CreateMasteringVoice(xa.cast(), &mut master, 0, 0, 0, ptr::null(), ptr::null(), 6),
            XAUDIO2_E_INVALID_CALL
        );
        assert!(master.is_null());
        assert_eq!(StartEngine(xa.cast()), XAUDIO2_E_INVALID_CALL);
    }

    #[test]
    fn bink_s_calls_play_a_buffer_through_the_null_sink_and_call_back() {
        static SAMPLES: [i16; 960] = [256; 960];
        let mut xa: *mut c_void = ptr::null_mut();
        assert_eq!(unsafe { create(Some(SinkBackend::Null), &mut xa) }, S_OK);
        let mut master = ptr::null_mut();
        assert_slot(xa, &ENGINE_VTBL.0, 7, CreateMasteringVoice as *const ());
        let create_master = |out: &mut *mut VoiceObject| {
            CreateMasteringVoice(xa.cast(), out, 0, 0, 0, ptr::null(), ptr::null(), 6)
        };
        assert_eq!(
            create_master(&mut master),
            S_OK
        );
        let format = WaveFormatEx {
            tag: WAVE_FORMAT_PCM,
            channels: 2,
            rate: 48_000,
            bytes_per_second: 192_000,
            block_align: 4,
            bits: 16,
            extra: 0,
        };
        let mut voice = ptr::null_mut();
        assert_slot(xa, &ENGINE_VTBL.0, 5, CreateSourceVoice as *const ());
        let callback = &CALLBACK as *const Callback as *const c_void;
        assert_eq!(
            CreateSourceVoice(
                xa.cast(),
                &mut voice,
                &format,
                VOICE_NOPITCH,
                1.0,
                callback.cast_mut(),
                ptr::null(),
                ptr::null()
            ),
            S_OK
        );
        assert_slot(voice.cast(), &SOURCE_VTBL.0, 21, SubmitSourceBuffer as *const ());
        assert_eq!(SubmitSourceBuffer(voice, &pcm16(&SAMPLES), ptr::null()), S_OK);
        assert_slot(voice.cast(), &SOURCE_VTBL.0, 26, SetFrequencyRatio as *const ());
        assert_eq!(SetFrequencyRatio(voice, 2.0, 0), XAUDIO2_E_INVALID_CALL);
        assert_slot(voice.cast(), &SOURCE_VTBL.0, 19, Start as *const ());
        assert_eq!(Start(voice, 0, 0), S_OK);
        assert_eq!(BUFFER_ENDS.wait_for(1), 1, "OnBufferEnd within 5 s");
        // A `Start` that lands inside a pass gets its first pass start from the next one.
        assert!(PASS_STARTS.wait_for(1) >= 1);
        let mut state = VoiceState::default();
        assert_slot(voice.cast(), &SOURCE_VTBL.0, 25, GetState as *const ());
        GetState(voice, &mut state, 0);
        assert_eq!((state.buffers_queued, { state.samples_played }), (0, 480));
        let mut mask = 0;
        assert_slot(master.cast(), &MASTER_VTBL.0, 19, GetChannelMask as *const ());
        assert_eq!(GetChannelMask(master, &mut mask), S_OK);
        assert_eq!(mask, 0x3);
        assert_slot(master.cast(), &MASTER_VTBL.0, 18, DestroyVoice as *const ());
        DestroyVoice(master);
        let mut again = ptr::null_mut();
        assert_eq!(
            create_master(&mut again),
            XAUDIO2_E_INVALID_CALL,
            "the master stays while a source sends to it"
        );
        DestroyVoice(voice);
        DestroyVoice(master);
        assert_slot(xa, &ENGINE_VTBL.0, 2, Release as *const ());
        assert_eq!(Release(xa.cast()), 0);
    }
}
