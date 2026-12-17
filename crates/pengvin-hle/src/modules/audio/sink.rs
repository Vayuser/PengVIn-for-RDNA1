use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use pengvin_probe::{Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    F32,
    I16,
}

impl SampleFormat {
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            SampleFormat::F32 => 4,
            SampleFormat::I16 => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioSpec {
    pub sample_rate: u32,
    pub channels: u16,
    pub format: SampleFormat,
    pub period_frames: u32,
    pub buffer_frames: u32,
}

impl Default for AudioSpec {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::F32,
            period_frames: 480,
            buffer_frames: 1920,
        }
    }
}

impl AudioSpec {
    pub fn validate(&self) -> Result<(), SinkError> {
        if !(8_000..=192_000).contains(&self.sample_rate) {
            return Err(SinkError::InvalidSpec("sample_rate out of range 8000..=192000"));
        }
        if !(1..=8).contains(&self.channels) {
            return Err(SinkError::InvalidSpec("channels out of range 1..=8"));
        }
        if self.period_frames == 0 {
            return Err(SinkError::InvalidSpec("period_frames must be non-zero"));
        }
        if self.buffer_frames < self.period_frames {
            return Err(SinkError::InvalidSpec(
                "buffer_frames must be >= period_frames",
            ));
        }
        Ok(())
    }

    pub const fn period_duration(&self) -> Duration {
        let nanos = (self.period_frames as u64) * 1_000_000_000 / (self.sample_rate as u64);
        Duration::from_nanos(if nanos == 0 { 1 } else { nanos })
    }

    pub const fn frame_bytes_f32(&self) -> usize {
        self.channels as usize * 4
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkBackend {
    PipeWirePulse,
    Alsa,
    Null,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SinkError {
    InvalidSpec(&'static str),
    BackendUnavailable(&'static str),
    OpenFailed(String),
}

impl fmt::Display for SinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SinkError::InvalidSpec(msg) => write!(f, "invalid audio spec: {msg}"),
            SinkError::BackendUnavailable(name) => write!(f, "audio backend unavailable: {name}"),
            SinkError::OpenFailed(msg) => write!(f, "audio backend open failed: {msg}"),
        }
    }
}

impl std::error::Error for SinkError {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PacingStats {
    pub wakes: u64,
    pub last_wake_us: u64,
    pub wake_interval_samples: u64,
    pub wake_interval_us_min: u64,
    pub wake_interval_us_max: u64,
    pub wake_interval_us_sum: u64,
    pub get_buffer_calls: u64,
    pub last_get_buffer_us: u64,
    pub wake_to_get_buffer_samples: u64,
    pub wake_to_get_buffer_us_min: u64,
    pub wake_to_get_buffer_us_max: u64,
    pub wake_to_get_buffer_us_sum: u64,
    pub last_wake_padding_frames: u32,
    pub wake_padding_frames_min: u32,
    pub wake_padding_frames_max: u32,
    pub wake_padding_frames_sum: u64,
    pub wake_write_samples: u64,
    pub current_wake_frames_written: u64,
    pub wake_frames_written_min: u64,
    pub wake_frames_written_max: u64,
    pub wake_frames_written_sum: u64,
}

impl PacingStats {
    pub fn avg_wake_interval_us(&self) -> u64 {
        self.wake_interval_us_sum.checked_div(self.wake_interval_samples).unwrap_or(0)
    }

    pub fn avg_wake_to_get_buffer_us(&self) -> u64 {
        self.wake_to_get_buffer_us_sum.checked_div(self.wake_to_get_buffer_samples).unwrap_or(0)
    }

    pub fn avg_wake_padding_frames(&self) -> u32 {
        self.wake_padding_frames_sum.checked_div(self.wakes).unwrap_or(0) as u32
    }

    pub fn avg_wake_frames_written(&self) -> u64 {
        self.wake_frames_written_sum.checked_div(self.wake_write_samples).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SinkStats {
    pub backend: SinkBackend,
    pub frames_written: u64,
    pub frames_played: u64,
    pub underruns: u64,
    pub padding_frames: u32,
    pub buffer_frames: u32,
    pub pacing: PacingStats,
}

#[derive(Debug, Clone, Copy, Default)]
struct PacingTracker {
    stats: PacingStats,
    wake_pending: bool,
    wake_gap_open: bool,
}

impl PacingTracker {
    fn flush_write_sample(&mut self) {
        let written = self.stats.current_wake_frames_written;
        if self.stats.wake_write_samples == 0 {
            self.stats.wake_frames_written_min = written;
            self.stats.wake_frames_written_max = written;
        } else {
            self.stats.wake_frames_written_min = self.stats.wake_frames_written_min.min(written);
            self.stats.wake_frames_written_max = self.stats.wake_frames_written_max.max(written);
        }
        self.stats.wake_write_samples += 1;
        self.stats.wake_frames_written_sum =
            self.stats.wake_frames_written_sum.saturating_add(written);
        self.stats.current_wake_frames_written = 0;
    }

    fn record_wake(&mut self, now_us: u64, padding_frames: u32) {
        if self.wake_gap_open {
            let interval = now_us.saturating_sub(self.stats.last_wake_us);
            if self.stats.wake_interval_samples == 0 {
                self.stats.wake_interval_us_min = interval;
                self.stats.wake_interval_us_max = interval;
            } else {
                self.stats.wake_interval_us_min = self.stats.wake_interval_us_min.min(interval);
                self.stats.wake_interval_us_max = self.stats.wake_interval_us_max.max(interval);
            }
            self.stats.wake_interval_samples += 1;
            self.stats.wake_interval_us_sum =
                self.stats.wake_interval_us_sum.saturating_add(interval);
            self.flush_write_sample();
        }

        self.stats.wakes += 1;
        self.stats.last_wake_us = now_us;
        self.stats.last_wake_padding_frames = padding_frames;
        if self.stats.wakes == 1 {
            self.stats.wake_padding_frames_min = padding_frames;
            self.stats.wake_padding_frames_max = padding_frames;
        } else {
            self.stats.wake_padding_frames_min =
                self.stats.wake_padding_frames_min.min(padding_frames);
            self.stats.wake_padding_frames_max =
                self.stats.wake_padding_frames_max.max(padding_frames);
        }
        self.stats.wake_padding_frames_sum = self
            .stats
            .wake_padding_frames_sum
            .saturating_add(u64::from(padding_frames));
        self.wake_pending = true;
        self.wake_gap_open = true;
    }

    fn record_get_buffer(&mut self, now_us: u64) {
        self.stats.get_buffer_calls += 1;
        self.stats.last_get_buffer_us = now_us;
        if self.wake_pending {
            self.wake_pending = false;
            let delay = now_us.saturating_sub(self.stats.last_wake_us);
            if self.stats.wake_to_get_buffer_samples == 0 {
                self.stats.wake_to_get_buffer_us_min = delay;
                self.stats.wake_to_get_buffer_us_max = delay;
            } else {
                self.stats.wake_to_get_buffer_us_min =
                    self.stats.wake_to_get_buffer_us_min.min(delay);
                self.stats.wake_to_get_buffer_us_max =
                    self.stats.wake_to_get_buffer_us_max.max(delay);
            }
            self.stats.wake_to_get_buffer_samples += 1;
            self.stats.wake_to_get_buffer_us_sum =
                self.stats.wake_to_get_buffer_us_sum.saturating_add(delay);
        }
    }

    fn record_write(&mut self, frames: u64) {
        if self.wake_gap_open {
            self.stats.current_wake_frames_written =
                self.stats.current_wake_frames_written.saturating_add(frames);
        }
    }

    fn on_stop(&mut self) {
        if self.wake_gap_open {
            self.flush_write_sample();
        }
        self.wake_pending = false;
        self.wake_gap_open = false;
    }

    fn snapshot(&self) -> PacingStats {
        self.stats
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct PacingState {
    lifetime: PacingTracker,
    window: PacingTracker,
}

impl PacingState {
    fn record_wake(&mut self, now_us: u64, padding_frames: u32) {
        self.lifetime.record_wake(now_us, padding_frames);
        self.window.record_wake(now_us, padding_frames);
    }

    fn record_get_buffer(&mut self, now_us: u64) {
        self.lifetime.record_get_buffer(now_us);
        self.window.record_get_buffer(now_us);
    }

    fn record_write(&mut self, frames: u64) {
        self.lifetime.record_write(frames);
        self.window.record_write(frames);
    }

    fn on_stop(&mut self) {
        self.lifetime.on_stop();
        self.window.on_stop();
    }

    fn snapshot(&self) -> PacingStats {
        self.lifetime.snapshot()
    }

    fn take_window(&mut self) -> PacingStats {
        let out = self.window.snapshot();
        self.window.stats = PacingStats {
            last_wake_us: out.last_wake_us,
            last_get_buffer_us: out.last_get_buffer_us,
            last_wake_padding_frames: out.last_wake_padding_frames,
            current_wake_frames_written: out.current_wake_frames_written,
            ..PacingStats::default()
        };
        out
    }
}

/// NaN maps to `0`.
#[inline]
pub fn f32_to_i16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    let clamped = sample.clamp(-1.0, 1.0);
    if clamped >= 1.0 {
        i16::MAX
    } else if clamped <= -1.0 {
        i16::MIN
    } else {
        (clamped * 32767.0).round() as i16
    }
}

#[inline]
pub fn i16_to_f32(sample: i16) -> f32 {
    (sample as f32) * (1.0 / 32768.0)
}

pub fn convert_i16_to_f32(src: &[i16], dst: &mut [f32]) {
    for (out, &s) in dst.iter_mut().zip(src.iter()) {
        *out = i16_to_f32(s);
    }
}

pub fn convert_f32_to_i16(src: &[f32], dst: &mut [i16]) {
    for (out, &s) in dst.iter_mut().zip(src.iter()) {
        *out = f32_to_i16(s);
    }
}

pub fn mix_add_f32(dst: &mut [f32], src: &[f32], gain: f32) {
    if gain == 0.0 || !gain.is_finite() {
        return;
    }
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        if s.is_finite() {
            *d += s * gain;
        }
    }
}

pub fn apply_volume_and_mute(buf: &mut [f32], volume: f32, muted: bool) {
    if muted || volume <= 0.0 || !volume.is_finite() {
        buf.fill(0.0);
        return;
    }
    for s in buf.iter_mut() {
        *s = if s.is_finite() {
            (*s * volume).clamp(-1.0, 1.0)
        } else {
            0.0
        };
    }
}

pub fn remap_channels_f32(
    src: &[f32],
    src_channels: u16,
    dst: &mut [f32],
    dst_channels: u16,
) -> usize {
    let sc = src_channels as usize;
    let dc = dst_channels as usize;
    if sc == 0 || dc == 0 {
        return 0;
    }
    let frames = (src.len() / sc).min(dst.len() / dc);
    if sc == dc {
        let samples = frames * sc;
        dst[..samples].copy_from_slice(&src[..samples]);
        return frames;
    }
    const INV_SQRT_2: f32 = std::f32::consts::FRAC_1_SQRT_2;
    for f in 0..frames {
        let s = &src[f * sc..(f + 1) * sc];
        let d = &mut dst[f * dc..(f + 1) * dc];
        match (sc, dc) {
            (1, 2) => {
                d[0] = s[0];
                d[1] = s[0];
            }
            (2, 1) => {
                d[0] = 0.5 * (s[0] + s[1]);
            }
            (6, 2) => {
                // FL, FR, FC, LFE, BL, BR
                d[0] = s[0] + INV_SQRT_2 * (s[2] + s[4]);
                d[1] = s[1] + INV_SQRT_2 * (s[2] + s[5]);
            }
            (8, 2) => {
                // FL, FR, FC, LFE, BL, BR, SL, SR
                d[0] = s[0] + INV_SQRT_2 * (s[2] + s[4] + s[6]);
                d[1] = s[1] + INV_SQRT_2 * (s[2] + s[5] + s[7]);
            }
            _ => {
                let copy = sc.min(dc);
                d[..copy].copy_from_slice(&s[..copy]);
                d[copy..].fill(0.0);
            }
        }
    }
    frames
}

pub struct PcmRing {
    data: Vec<f32>,
    channels: usize,
    capacity_frames: usize,
    read_frame: usize,
    write_frame: usize,
    len_frames: usize,
    total_written: u64,
    total_read: u64,
    underruns: u64,
}

impl PcmRing {
    pub fn new(capacity_frames: usize, channels: usize) -> Self {
        let cap = capacity_frames.max(1);
        let ch = channels.max(1);
        Self {
            data: vec![0.0; cap * ch],
            channels: ch,
            capacity_frames: cap,
            read_frame: 0,
            write_frame: 0,
            len_frames: 0,
            total_written: 0,
            total_read: 0,
            underruns: 0,
        }
    }

    pub fn capacity_frames(&self) -> usize {
        self.capacity_frames
    }

    pub fn available_read_frames(&self) -> usize {
        self.len_frames
    }

    pub fn available_write_frames(&self) -> usize {
        self.capacity_frames - self.len_frames
    }

    pub fn frames_written(&self) -> u64 {
        self.total_written
    }

    pub fn frames_read(&self) -> u64 {
        self.total_read
    }

    pub fn underruns(&self) -> u64 {
        self.underruns
    }

    pub fn clear(&mut self) {
        self.read_frame = 0;
        self.write_frame = 0;
        self.len_frames = 0;
    }

    pub fn write_frames(&mut self, samples: &[f32]) -> usize {
        let incoming = samples.len() / self.channels;
        let to_write = incoming.min(self.available_write_frames());
        if to_write == 0 {
            return 0;
        }
        let first = to_write.min(self.capacity_frames - self.write_frame);
        let second = to_write - first;
        let ch = self.channels;
        self.data[self.write_frame * ch..(self.write_frame + first) * ch]
            .copy_from_slice(&samples[..first * ch]);
        if second > 0 {
            self.data[..second * ch]
                .copy_from_slice(&samples[first * ch..(first + second) * ch]);
        }
        self.write_frame = (self.write_frame + to_write) % self.capacity_frames;
        self.len_frames += to_write;
        self.total_written += to_write as u64;
        to_write
    }

    pub fn read_frames(&mut self, dst: &mut [f32]) -> usize {
        let want = dst.len() / self.channels;
        let ch = self.channels;
        let to_read = want.min(self.len_frames);
        if to_read > 0 {
            let first = to_read.min(self.capacity_frames - self.read_frame);
            let second = to_read - first;
            dst[..first * ch]
                .copy_from_slice(&self.data[self.read_frame * ch..(self.read_frame + first) * ch]);
            if second > 0 {
                dst[first * ch..(first + second) * ch].copy_from_slice(&self.data[..second * ch]);
            }
            self.read_frame = (self.read_frame + to_read) % self.capacity_frames;
            self.len_frames -= to_read;
            self.total_read += to_read as u64;
        }
        if to_read < want {
            dst[to_read * ch..want * ch].fill(0.0);
            self.underruns += 1;
        }
        to_read
    }
}

trait AudioBackend: Send {
    fn kind(&self) -> SinkBackend;
    fn write_period(&mut self, samples: &[f32], frames: usize) -> Result<(), String>;
    fn flush(&mut self);
}

struct NullBackend {
    period: Duration,
    next_deadline: Option<Instant>,
}

impl NullBackend {
    fn new(spec: AudioSpec) -> Self {
        Self {
            period: spec.period_duration(),
            next_deadline: None,
        }
    }
}

impl AudioBackend for NullBackend {
    fn kind(&self) -> SinkBackend {
        SinkBackend::Null
    }

    fn write_period(&mut self, _samples: &[f32], _frames: usize) -> Result<(), String> {
        let now = Instant::now();
        let target = match self.next_deadline {
            Some(prev) => {
                let next = prev + self.period;
                if next + self.period * 4 < now {
                    now + self.period
                } else {
                    next
                }
            }
            None => now + self.period,
        };
        if let Some(wait) = target.checked_duration_since(now) {
            thread::sleep(wait);
        }
        self.next_deadline = Some(target);
        Ok(())
    }

    fn flush(&mut self) {
        self.next_deadline = None;
    }
}

mod linux_backends {
    use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::ptr::null;

    use super::{AudioBackend, AudioSpec, SinkBackend, SinkError, convert_f32_to_i16};

    struct DynLib {
        handle: *mut c_void,
    }

    // SAFETY: dlopen handles are process-global opaque pointers.
    unsafe impl Send for DynLib {}

    impl DynLib {
        fn open(names: &[&str]) -> Option<Self> {
            for &name in names {
                let Ok(cname) = CString::new(name) else {
                    continue;
                };
                // SAFETY: NUL-terminated library name, RTLD_LAZY | RTLD_LOCAL.
                let handle = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
                if !handle.is_null() {
                    return Some(Self { handle });
                }
            }
            None
        }

        unsafe fn sym<F: Copy>(&self, name: &CStr) -> Option<F> {
            // SAFETY: live dlopen handle and NUL-terminated symbol name.
            let ptr = unsafe { libc::dlsym(self.handle, name.as_ptr()) };
            if ptr.is_null() {
                return None;
            }
            // SAFETY: caller supplies the exact C function pointer type `F`.
            Some(unsafe { std::mem::transmute_copy(&ptr) })
        }
    }

    impl Drop for DynLib {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: opened by `dlopen` in `DynLib::open`.
                unsafe { libc::dlclose(self.handle) };
            }
        }
    }

    const PA_STREAM_PLAYBACK: c_int = 1;
    const PA_SAMPLE_FLOAT32LE: c_int = 5;

    #[repr(C)]
    struct PaSampleSpec {
        format: c_int,
        rate: u32,
        channels: u8,
    }

    #[repr(C)]
    struct PaBufferAttr {
        maxlength: u32,
        tlength: u32,
        prebuf: u32,
        minreq: u32,
        fragsize: u32,
    }

    type PaSimpleNewFn = unsafe extern "C" fn(
        server: *const c_char,
        name: *const c_char,
        dir: c_int,
        dev: *const c_char,
        stream_name: *const c_char,
        ss: *const PaSampleSpec,
        map: *const c_void,
        attr: *const PaBufferAttr,
        error: *mut c_int,
    ) -> *mut c_void;
    type PaSimpleWriteFn = unsafe extern "C" fn(
        s: *mut c_void,
        data: *const c_void,
        bytes: usize,
        error: *mut c_int,
    ) -> c_int;
    type PaSimpleFlushFn = unsafe extern "C" fn(s: *mut c_void, error: *mut c_int) -> c_int;
    type PaSimpleFreeFn = unsafe extern "C" fn(s: *mut c_void);

    pub(super) struct PulseSimpleBackend {
        _lib: DynLib,
        stream: *mut c_void,
        write_fn: PaSimpleWriteFn,
        flush_fn: PaSimpleFlushFn,
        free_fn: PaSimpleFreeFn,
        channels: usize,
    }

    // SAFETY: the `pa_simple` handle is owned exclusively by the audio sink
    // thread once moved into it.
    unsafe impl Send for PulseSimpleBackend {}

    impl PulseSimpleBackend {
        pub(super) fn open(spec: AudioSpec) -> Result<Self, SinkError> {
            let lib = DynLib::open(&["libpulse-simple.so.0", "libpulse-simple.so"])
                .ok_or(SinkError::BackendUnavailable("libpulse-simple.so.0"))?;
            // SAFETY: exact `<pulse/simple.h>` ABI signatures.
            let (new_fn, write_fn, flush_fn, free_fn) = unsafe {
                (
                    lib.sym::<PaSimpleNewFn>(c"pa_simple_new"),
                    lib.sym::<PaSimpleWriteFn>(c"pa_simple_write"),
                    lib.sym::<PaSimpleFlushFn>(c"pa_simple_flush"),
                    lib.sym::<PaSimpleFreeFn>(c"pa_simple_free"),
                )
            };
            let (Some(new_fn), Some(write_fn), Some(flush_fn), Some(free_fn)) =
                (new_fn, write_fn, flush_fn, free_fn)
            else {
                return Err(SinkError::BackendUnavailable("pa_simple_* symbols"));
            };

            let ss = PaSampleSpec {
                format: PA_SAMPLE_FLOAT32LE,
                rate: spec.sample_rate,
                channels: spec.channels as u8,
            };
            let period_bytes = (spec.period_frames as usize * spec.frame_bytes_f32()) as u32;
            let buffer_bytes = (spec.buffer_frames as usize * spec.frame_bytes_f32()) as u32;
            let attr = PaBufferAttr {
                maxlength: buffer_bytes.saturating_mul(2).max(period_bytes.saturating_mul(4)),
                tlength: period_bytes.saturating_mul(2),
                prebuf: u32::MAX,
                minreq: period_bytes,
                fragsize: u32::MAX,
            };
            let mut err: c_int = 0;
            // SAFETY: valid C strings and stack structs; `pa_simple_new` copies them.
            let stream = unsafe {
                new_fn(
                    null(),
                    c"PengVIn".as_ptr(),
                    PA_STREAM_PLAYBACK,
                    null(),
                    c"Audio Output".as_ptr(),
                    &ss,
                    null(),
                    &attr,
                    &mut err,
                )
            };
            if stream.is_null() {
                return Err(SinkError::OpenFailed(format!(
                    "pa_simple_new failed (error={err})"
                )));
            }
            Ok(Self {
                _lib: lib,
                stream,
                write_fn,
                flush_fn,
                free_fn,
                channels: spec.channels as usize,
            })
        }
    }

    impl AudioBackend for PulseSimpleBackend {
        fn kind(&self) -> SinkBackend {
            SinkBackend::PipeWirePulse
        }

        fn write_period(&mut self, samples: &[f32], frames: usize) -> Result<(), String> {
            let bytes = frames * self.channels * 4;
            let mut err: c_int = 0;
            // SAFETY: `samples` holds at least `frames * channels` f32s.
            let rc = unsafe { (self.write_fn)(self.stream, samples.as_ptr().cast(), bytes, &mut err) };
            if rc < 0 {
                return Err(format!("pa_simple_write failed (error={err})"));
            }
            Ok(())
        }

        fn flush(&mut self) {
            let mut err: c_int = 0;
            // SAFETY: live `pa_simple` handle.
            unsafe {
                (self.flush_fn)(self.stream, &mut err);
            }
        }
    }

    impl Drop for PulseSimpleBackend {
        fn drop(&mut self) {
            if !self.stream.is_null() {
                let mut err: c_int = 0;
                // SAFETY: live `pa_simple` handle; flushed and freed once before `_lib` drops.
                unsafe {
                    (self.flush_fn)(self.stream, &mut err);
                    (self.free_fn)(self.stream);
                }
                self.stream = std::ptr::null_mut();
            }
        }
    }

    const SND_PCM_STREAM_PLAYBACK: c_int = 0;
    const SND_PCM_FORMAT_S16_LE: c_int = 2;
    const SND_PCM_FORMAT_FLOAT_LE: c_int = 14;
    const SND_PCM_ACCESS_RW_INTERLEAVED: c_int = 3;

    type SndPcmOpenFn = unsafe extern "C" fn(
        pcmp: *mut *mut c_void,
        name: *const c_char,
        stream: c_int,
        mode: c_int,
    ) -> c_int;
    type SndPcmSetParamsFn = unsafe extern "C" fn(
        pcm: *mut c_void,
        format: c_int,
        access: c_int,
        channels: c_uint,
        rate: c_uint,
        soft_resample: c_int,
        latency: c_uint,
    ) -> c_int;
    type SndPcmWriteiFn =
        unsafe extern "C" fn(pcm: *mut c_void, buffer: *const c_void, size: c_ulong) -> c_long;
    type SndPcmRecoverFn =
        unsafe extern "C" fn(pcm: *mut c_void, err: c_int, silent: c_int) -> c_int;
    type SndPcmDropFn = unsafe extern "C" fn(pcm: *mut c_void) -> c_int;
    type SndPcmCloseFn = unsafe extern "C" fn(pcm: *mut c_void) -> c_int;

    pub(super) struct AlsaBackend {
        _lib: DynLib,
        pcm: *mut c_void,
        writei_fn: SndPcmWriteiFn,
        recover_fn: SndPcmRecoverFn,
        drop_fn: SndPcmDropFn,
        close_fn: SndPcmCloseFn,
        channels: usize,
        use_s16: bool,
        s16_scratch: Vec<i16>,
    }

    // SAFETY: the `snd_pcm_t` handle is owned exclusively by the audio sink thread.
    unsafe impl Send for AlsaBackend {}

    impl AlsaBackend {
        pub(super) fn open(spec: AudioSpec) -> Result<Self, SinkError> {
            let lib = DynLib::open(&["libasound.so.2", "libasound.so"])
                .ok_or(SinkError::BackendUnavailable("libasound.so.2"))?;
            // SAFETY: exact `<alsa/pcm.h>` ABI signatures.
            let (open_fn, set_params_fn, writei_fn, recover_fn, drop_fn, close_fn) = unsafe {
                (
                    lib.sym::<SndPcmOpenFn>(c"snd_pcm_open"),
                    lib.sym::<SndPcmSetParamsFn>(c"snd_pcm_set_params"),
                    lib.sym::<SndPcmWriteiFn>(c"snd_pcm_writei"),
                    lib.sym::<SndPcmRecoverFn>(c"snd_pcm_recover"),
                    lib.sym::<SndPcmDropFn>(c"snd_pcm_drop"),
                    lib.sym::<SndPcmCloseFn>(c"snd_pcm_close"),
                )
            };
            let (
                Some(open_fn),
                Some(set_params_fn),
                Some(writei_fn),
                Some(recover_fn),
                Some(drop_fn),
                Some(close_fn),
            ) = (open_fn, set_params_fn, writei_fn, recover_fn, drop_fn, close_fn)
            else {
                return Err(SinkError::BackendUnavailable("snd_pcm_* symbols"));
            };

            let mut pcm: *mut c_void = std::ptr::null_mut();
            // SAFETY: valid device string `"default"` and out pointer.
            let rc = unsafe { open_fn(&mut pcm, c"default".as_ptr(), SND_PCM_STREAM_PLAYBACK, 0) };
            if rc < 0 || pcm.is_null() {
                return Err(SinkError::OpenFailed(format!(
                    "snd_pcm_open(default) failed (rc={rc})"
                )));
            }

            let period_us = (spec.period_frames as u64 * 1_000_000 / spec.sample_rate as u64) as u32;
            let latency_us = period_us.saturating_mul(2).clamp(10_000, 50_000);

            // SAFETY: live `pcm` handle from `snd_pcm_open`.
            let float_rc = unsafe {
                set_params_fn(
                    pcm,
                    SND_PCM_FORMAT_FLOAT_LE,
                    SND_PCM_ACCESS_RW_INTERLEAVED,
                    spec.channels as c_uint,
                    spec.sample_rate as c_uint,
                    1,
                    latency_us as c_uint,
                )
            };
            let use_s16 = if float_rc == 0 {
                false
            } else {
                // SAFETY: live `pcm` handle.
                let s16_rc = unsafe {
                    set_params_fn(
                        pcm,
                        SND_PCM_FORMAT_S16_LE,
                        SND_PCM_ACCESS_RW_INTERLEAVED,
                        spec.channels as c_uint,
                        spec.sample_rate as c_uint,
                        1,
                        latency_us as c_uint,
                    )
                };
                if s16_rc < 0 {
                    // SAFETY: live `pcm` handle.
                    unsafe { close_fn(pcm) };
                    return Err(SinkError::OpenFailed(format!(
                        "snd_pcm_set_params failed (float={float_rc}, s16={s16_rc})"
                    )));
                }
                true
            };

            Ok(Self {
                _lib: lib,
                pcm,
                writei_fn,
                recover_fn,
                drop_fn,
                close_fn,
                channels: spec.channels as usize,
                use_s16,
                s16_scratch: Vec::new(),
            })
        }
    }

    impl AudioBackend for AlsaBackend {
        fn kind(&self) -> SinkBackend {
            SinkBackend::Alsa
        }

        fn write_period(&mut self, samples: &[f32], frames: usize) -> Result<(), String> {
            let total_samples = frames * self.channels;
            let mut offset_frames = 0usize;
            if self.use_s16 {
                if self.s16_scratch.len() < total_samples {
                    self.s16_scratch.resize(total_samples, 0);
                }
                convert_f32_to_i16(&samples[..total_samples], &mut self.s16_scratch[..total_samples]);
            }
            while offset_frames < frames {
                let remaining = (frames - offset_frames) as c_ulong;
                let ptr: *const c_void = if self.use_s16 {
                    // SAFETY: `offset_frames * channels < total_samples <= s16_scratch.len()`.
                    unsafe { self.s16_scratch.as_ptr().add(offset_frames * self.channels).cast() }
                } else {
                    // SAFETY: `offset_frames * channels < total_samples <= samples.len()`.
                    unsafe { samples.as_ptr().add(offset_frames * self.channels).cast() }
                };
                // SAFETY: live `pcm` handle and valid buffer of `remaining` frames.
                let written = unsafe { (self.writei_fn)(self.pcm, ptr, remaining) };
                if written < 0 {
                    // SAFETY: recover XRUN/EINTR/ESTRPIPE silently.
                    let rec = unsafe { (self.recover_fn)(self.pcm, written as c_int, 1) };
                    if rec < 0 {
                        return Err(format!("snd_pcm_writei recovery failed (rc={rec})"));
                    }
                    continue;
                }
                if written == 0 {
                    break;
                }
                offset_frames += written as usize;
            }
            Ok(())
        }

        fn flush(&mut self) {
            // SAFETY: live `pcm` handle.
            unsafe {
                (self.drop_fn)(self.pcm);
            }
        }
    }

    impl Drop for AlsaBackend {
        fn drop(&mut self) {
            if !self.pcm.is_null() {
                // SAFETY: live `pcm` handle; dropped and closed once before `_lib` drops.
                unsafe {
                    (self.drop_fn)(self.pcm);
                    (self.close_fn)(self.pcm);
                }
                self.pcm = std::ptr::null_mut();
            }
        }
    }
}

fn muted() -> bool {
    crate::settings::settings().mute
}

fn open_backend(spec: AudioSpec, preferred: Option<SinkBackend>) -> Result<Box<dyn AudioBackend>, SinkError> {
    if let Some(kind) = preferred {
        return match kind {
            SinkBackend::Null => Ok(Box::new(NullBackend::new(spec))),
            SinkBackend::PipeWirePulse => {
                Ok(Box::new(linux_backends::PulseSimpleBackend::open(spec)?))
            }
            SinkBackend::Alsa => Ok(Box::new(linux_backends::AlsaBackend::open(spec)?)),
        };
    }

    if muted() {
        tracing::info!("audio sink: using Null backend (audio.mute)");
        return Ok(Box::new(NullBackend::new(spec)));
    }

    match linux_backends::PulseSimpleBackend::open(spec) {
        Ok(b) => {
            tracing::info!(
                rate = spec.sample_rate,
                channels = spec.channels,
                period_frames = spec.period_frames,
                "audio sink: opened PipeWire/PulseSimple backend"
            );
            return Ok(Box::new(b));
        }
        Err(e) => tracing::debug!("audio sink: PipeWire/PulseSimple unavailable: {e}"),
    }
    match linux_backends::AlsaBackend::open(spec) {
        Ok(b) => {
            tracing::info!(
                rate = spec.sample_rate,
                channels = spec.channels,
                period_frames = spec.period_frames,
                "audio sink: opened ALSA backend"
            );
            return Ok(Box::new(b));
        }
        Err(e) => tracing::debug!("audio sink: ALSA unavailable: {e}"),
    }

    tracing::info!(
        rate = spec.sample_rate,
        channels = spec.channels,
        "audio sink: falling back to paced Null backend"
    );
    Ok(Box::new(NullBackend::new(spec)))
}

pub(super) struct SharedState {
    id: u64,
    source: &'static str,
    opened_at: Instant,
    ring: Mutex<PcmRing>,
    ctrl_lock: Mutex<CtrlState>,
    ctrl_cv: Condvar,
    /// Mirrors `ctrl_lock.running` so `record_wake` can serialize against `stop()`
    /// inside `pacing.lock()` without nesting `ctrl_lock` and `pacing`.
    running: AtomicBool,
    volume_bits: AtomicU32,
    muted: AtomicBool,
    frames_played: AtomicU64,
    backend_kind: Mutex<SinkBackend>,
    period_callback: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    pub(super) period_frames: u32,
    /// Monotonic count of frames drained by `pw_native::mix_sinks` (never reset on `stop`/`reset`).
    pub(super) pw_drained_frames: AtomicU64,
    /// Sole-writer (`notify_loop`) cursor tracking notified frames; never exceeds `pw_drained_frames`.
    pub(super) pw_notified_frames: AtomicU64,
    /// Last PipeWire cycle length drained by `pw_native::mix_sinks`.
    pub(super) pw_last_cycle_frames: AtomicU32,
    /// Monotonic count of non-empty producer writes; lets `notify_loop` issue a follow-up wake
    /// only after the title has answered the previous one.
    pub(super) pw_write_epoch: AtomicU64,
    /// `pw_write_epoch` observed when `notify_loop` last woke this sink.
    pub(super) pw_woken_write_epoch: AtomicU64,
    pacing: Mutex<PacingState>,
}

impl SharedState {
    fn elapsed_us(&self) -> u64 {
        let us = self.opened_at.elapsed().as_micros();
        u64::try_from(us).unwrap_or(u64::MAX)
    }

    pub(super) fn record_wake(&self, padding_frames: u32) -> bool {
        let mut pacing = self.pacing.lock().unwrap_or_else(|e| e.into_inner());
        if !self.running.load(Ordering::SeqCst) {
            return false;
        }
        pacing.record_wake(self.elapsed_us(), padding_frames);
        true
    }

    fn record_get_buffer(&self) {
        let now_us = self.elapsed_us();
        self.pacing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_get_buffer(now_us);
    }

    fn record_write(&self, frames: u64) {
        self.pacing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_write(frames);
    }

    fn on_stop(&self) {
        self.pacing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_stop();
    }

    fn read_ring_counters(&self) -> (u64, u64, u32, u32) {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        (
            ring.frames_written(),
            ring.underruns(),
            ring.available_read_frames() as u32,
            ring.capacity_frames() as u32,
        )
    }

    fn stats_snapshot(&self) -> SinkStats {
        let (frames_written, underruns, padding_frames, buffer_frames) = self.read_ring_counters();
        let pacing = self
            .pacing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot();
        let backend = *self
            .backend_kind
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        SinkStats {
            backend,
            frames_written,
            frames_played: self.frames_played.load(Ordering::Relaxed),
            underruns,
            padding_frames,
            buffer_frames,
            pacing,
        }
    }

    fn take_window_snapshot(&self) -> SinkStats {
        let (frames_written, underruns, padding_frames, buffer_frames) = self.read_ring_counters();
        let pacing = self
            .pacing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_window();
        let backend = *self
            .backend_kind
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        SinkStats {
            backend,
            frames_written,
            frames_played: self.frames_played.load(Ordering::Relaxed),
            underruns,
            padding_frames,
            buffer_frames,
            pacing,
        }
    }
}

const STATS_LOG_INTERVAL: Duration = Duration::from_secs(5);

struct StatsEntry {
    sink: Weak<SharedState>,
    last_frames_written: u64,
    last_frames_played: u64,
    last_underruns: u64,
}

struct StatsLogRow {
    id: u64,
    source: &'static str,
    backend: SinkBackend,
    frames_written: u64,
    frames_played: u64,
    underruns: u64,
    padding_frames: u32,
    buffer_frames: u32,
    pacing: PacingStats,
}

static STATS_SINKS: Mutex<Vec<StatsEntry>> = Mutex::new(Vec::new());
static STATS_THREAD: OnceLock<()> = OnceLock::new();

fn poll_stats_entries(entries: &mut Vec<StatsEntry>) -> Vec<StatsLogRow> {
    let mut rows = Vec::new();
    entries.retain_mut(|entry| {
        let Some(shared) = entry.sink.upgrade() else {
            return false;
        };
        let win = shared.take_window_snapshot();
        let delta_written = win.frames_written.saturating_sub(entry.last_frames_written);
        let delta_played = win.frames_played.saturating_sub(entry.last_frames_played);
        let delta_underruns = win.underruns.saturating_sub(entry.last_underruns);
        entry.last_frames_written = win.frames_written;
        entry.last_frames_played = win.frames_played;
        entry.last_underruns = win.underruns;

        if win.pacing.wakes > 0 || delta_written > 0 || delta_underruns > 0 {
            rows.push(StatsLogRow {
                id: shared.id,
                source: shared.source,
                backend: win.backend,
                frames_written: delta_written,
                frames_played: delta_played,
                underruns: delta_underruns,
                padding_frames: win.padding_frames,
                buffer_frames: win.buffer_frames,
                pacing: win.pacing,
            });
        }
        true
    });
    rows
}

fn register_stats_sink(shared: &Arc<SharedState>) {
    STATS_SINKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(StatsEntry {
            sink: Arc::downgrade(shared),
            last_frames_written: 0,
            last_frames_played: 0,
            last_underruns: 0,
        });
    STATS_THREAD.get_or_init(|| {
        if let Err(err) = pengvin_linux::thread::spawn(
            pengvin_linux::thread::Class::Background,
            "pengvin-audio-stats",
            0,
            || loop {
                thread::sleep(STATS_LOG_INTERVAL);
                let rows = {
                    let mut entries = STATS_SINKS.lock().unwrap_or_else(|e| e.into_inner());
                    poll_stats_entries(&mut entries)
                };
                for row in rows {
                    tracing::info!(
                        id = row.id,
                        source = %row.source,
                        backend = ?row.backend,
                        frames_written = row.frames_written,
                        frames_played = row.frames_played,
                        underruns = row.underruns,
                        padding_frames = row.padding_frames,
                        buffer_frames = row.buffer_frames,
                        wakes = row.pacing.wakes,
                        wake_interval_avg_us = row.pacing.avg_wake_interval_us(),
                        wake_interval_max_us = row.pacing.wake_interval_us_max,
                        get_buffer_calls = row.pacing.get_buffer_calls,
                        wake_to_get_buffer_avg_us = row.pacing.avg_wake_to_get_buffer_us(),
                        wake_to_get_buffer_max_us = row.pacing.wake_to_get_buffer_us_max,
                        wake_frames_min = row.pacing.wake_frames_written_min,
                        wake_frames_avg = row.pacing.avg_wake_frames_written(),
                        wake_frames_max = row.pacing.wake_frames_written_max,
                        wake_padding_min = row.pacing.wake_padding_frames_min,
                        wake_padding_avg = row.pacing.avg_wake_padding_frames(),
                        wake_padding_max = row.pacing.wake_padding_frames_max,
                        "audio sink: stats"
                    );
                }
            },
        ) {
            tracing::warn!("audio sink: failed to spawn stats logger thread: {err}");
        }
    });
}

struct CtrlState {
    running: bool,
    shutdown: bool,
}

const SINK_CALLER_DEPTH: usize = 8;

static NEXT_SINK_ID: AtomicU64 = AtomicU64::new(1);
static LIVE_SINKS: AtomicUsize = AtomicUsize::new(0);
static LAST_OPEN: Mutex<Option<Instant>> = Mutex::new(None);

fn callers_field(raw: String) -> String {
    if raw.is_empty() { "-".to_owned() } else { raw }
}

pub(super) fn sink_callers() -> String {
    callers_field(pengvin_loader::title_callers(SINK_CALLER_DEPTH))
}

fn current_tid() -> i64 {
    // SAFETY: `gettid` takes no arguments and cannot fail.
    unsafe { libc::syscall(libc::SYS_gettid) as i64 }
}

pub struct AudioSink {
    spec: AudioSpec,
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<()>>,
    native: Option<pw_native::Handle>,
}

const INITIAL_REOPEN_BACKOFF: Duration = Duration::from_millis(100);
const MAX_REOPEN_BACKOFF: Duration = Duration::from_secs(5);

type BackendFactory = Box<dyn FnMut() -> Option<Box<dyn AudioBackend>> + Send>;

impl AudioSink {
    pub fn open(spec: AudioSpec) -> Result<Self, SinkError> {
        Self::open_for(spec, "direct")
    }

    pub fn open_for(spec: AudioSpec, source: &'static str) -> Result<Self, SinkError> {
        spec.validate()?;
        let backend = open_backend(spec, None)?;
        let reopen: Option<BackendFactory> = if muted() {
            None
        } else {
            Some(Box::new(move || {
                open_backend(spec, None)
                    .ok()
                    .filter(|b| b.kind() != SinkBackend::Null)
            }))
        };
        let native = backend.kind() == SinkBackend::PipeWirePulse;
        Ok(Self::from_backend(
            spec,
            backend,
            reopen,
            INITIAL_REOPEN_BACKOFF,
            native,
            source,
        ))
    }

    pub fn open_with_backend(spec: AudioSpec, backend_kind: SinkBackend) -> Result<Self, SinkError> {
        Self::open_with_backend_for(spec, backend_kind, "direct")
    }

    pub fn open_with_backend_for(
        spec: AudioSpec,
        backend_kind: SinkBackend,
        source: &'static str,
    ) -> Result<Self, SinkError> {
        spec.validate()?;
        let backend = open_backend(spec, Some(backend_kind))?;
        let reopen: Option<BackendFactory> = if backend_kind == SinkBackend::Null {
            None
        } else {
            Some(Box::new(move || open_backend(spec, Some(backend_kind)).ok()))
        };
        let native = backend_kind == SinkBackend::PipeWirePulse;
        Ok(Self::from_backend(
            spec,
            backend,
            reopen,
            INITIAL_REOPEN_BACKOFF,
            native,
            source,
        ))
    }

    fn from_backend(
        spec: AudioSpec,
        mut backend: Box<dyn AudioBackend>,
        mut reopen: Option<BackendFactory>,
        initial_backoff: Duration,
        want_native: bool,
        source: &'static str,
    ) -> Self {
        let id = NEXT_SINK_ID.fetch_add(1, Ordering::Relaxed);
        let opened_at = Instant::now();
        let since_prev_ms: i64 = {
            let mut last = LAST_OPEN.lock().unwrap_or_else(|e| e.into_inner());
            let delta = last
                .map(|prev| opened_at.saturating_duration_since(prev).as_millis() as i64)
                .unwrap_or(-1);
            *last = Some(opened_at);
            delta
        };
        let live = LIVE_SINKS.fetch_add(1, Ordering::Relaxed) + 1;
        let callers = sink_callers();
        let tid = current_tid();
        let initial_kind = backend.kind();
        let shared = Arc::new(SharedState {
            id,
            source,
            opened_at,
            ring: Mutex::new(PcmRing::new(
                spec.buffer_frames as usize,
                spec.channels as usize,
            )),
            ctrl_lock: Mutex::new(CtrlState {
                running: false,
                shutdown: false,
            }),
            ctrl_cv: Condvar::new(),
            running: AtomicBool::new(false),
            volume_bits: AtomicU32::new(1.0_f32.to_bits()),
            muted: AtomicBool::new(false),
            frames_played: AtomicU64::new(0),
            backend_kind: Mutex::new(initial_kind),
            period_callback: Mutex::new(None),
            period_frames: spec.period_frames,
            pw_drained_frames: AtomicU64::new(0),
            pw_notified_frames: AtomicU64::new(0),
            pw_last_cycle_frames: AtomicU32::new(0),
            pw_write_epoch: AtomicU64::new(0),
            pw_woken_write_epoch: AtomicU64::new(0),
            pacing: Mutex::new(PacingState::default()),
        });
        register_stats_sink(&shared);

        // PipeWire's realtime thread drives the consumer when the native stream opens; the worker
        // then has nothing to do and exits.
        let native = if want_native {
            match pw_native::open(spec, Arc::clone(&shared)) {
                Ok(handle) => Some(handle),
                Err(reason) => {
                    tracing::warn!(
                        %reason,
                        backend = ?backend.kind(),
                        "audio pw-native: not opened; the sink plays through its existing backend"
                    );
                    None
                }
            }
        } else {
            None
        };
        let native_on = native.is_some();

        tracing::info!(
            id,
            source = %source,
            backend = ?initial_kind,
            pw_native = native_on,
            rate = spec.sample_rate,
            channels = spec.channels,
            period_frames = spec.period_frames,
            buffer_frames = spec.buffer_frames,
            live,
            since_prev_ms,
            tid,
            callers = %callers,
            "audio sink: created"
        );

        let thread_shared = Arc::clone(&shared);
        let worker = match pengvin_linux::thread::spawn(
            pengvin_linux::thread::Class::Audio,
            "pengvin audio sink",
            0,
            move || {
                if native_on {
                    loop {
                        if thread_shared
                            .ctrl_lock
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .shutdown
                        {
                            return;
                        }
                        if pw_native::native_failed() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                    tracing::warn!("audio pw-native: stream failed; continuing on the worker backend");
                }
                let period_frames = spec.period_frames as usize;
                let channels = spec.channels as usize;
                let mut period_buf = vec![0.0_f32; period_frames * channels];
                let mut was_running = false;
                let mut backoff = initial_backoff;
                let mut next_reopen: Option<Instant> = None;

                loop {
                    {
                        let mut ctrl = thread_shared
                            .ctrl_lock
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        while !ctrl.running && !ctrl.shutdown {
                            if was_running {
                                backend.flush();
                                was_running = false;
                            }
                            ctrl = thread_shared
                                .ctrl_cv
                                .wait(ctrl)
                                .unwrap_or_else(|e| e.into_inner());
                        }
                        if ctrl.shutdown {
                            backend.flush();
                            break;
                        }
                    }
                    was_running = true;

                    if let Some(deadline) = next_reopen
                        && Instant::now() >= deadline
                    {
                        if let Some(factory) = reopen.as_mut() {
                            if let Some(recovered) = factory() {
                                let kind = recovered.kind();
                                tracing::info!(?kind, "audio sink: recovered backend after error");
                                backend = recovered;
                                *thread_shared
                                    .backend_kind
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner()) = kind;
                                next_reopen = None;
                                backoff = initial_backoff;
                            } else {
                                backoff = (backoff.saturating_mul(2)).min(MAX_REOPEN_BACKOFF);
                                next_reopen = Some(Instant::now() + backoff);
                            }
                        } else {
                            next_reopen = None;
                        }
                    }

                    let padding_after_read = {
                        let mut ring = thread_shared
                            .ring
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        ring.read_frames(&mut period_buf);
                        ring.available_read_frames() as u32
                    };

                    let cb = thread_shared
                        .period_callback
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some(cb) = cb
                        && thread_shared.record_wake(padding_after_read)
                    {
                        cb();
                    }

                    let volume = f32::from_bits(thread_shared.volume_bits.load(Ordering::Relaxed));
                    let muted = thread_shared.muted.load(Ordering::Relaxed);
                    apply_volume_and_mute(&mut period_buf, volume, muted);

                    if let Err(err) = backend.write_period(&period_buf, period_frames) {
                        tracing::warn!(
                            backoff_ms = backoff.as_millis() as u64,
                            "audio sink write failed ({err}); falling back to Null and scheduling reopen"
                        );
                        backend = Box::new(NullBackend::new(spec));
                        *thread_shared
                            .backend_kind
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = SinkBackend::Null;
                        if reopen.is_some() {
                            next_reopen = Some(Instant::now() + backoff);
                            backoff = (backoff.saturating_mul(2)).min(MAX_REOPEN_BACKOFF);
                        }
                        let _ = backend.write_period(&period_buf, period_frames);
                    } else if next_reopen.is_none() {
                        backoff = initial_backoff;
                    }

                    thread_shared
                        .frames_played
                        .fetch_add(period_frames as u64, Ordering::Relaxed);
                }
            },
        ) {
            Ok(handle) => Some(handle),
            Err(err) => {
                tracing::error!("audio sink: failed to spawn playback thread: {err}");
                None
            }
        };

        Self {
            spec,
            shared,
            worker,
            native,
        }
    }

    pub fn id(&self) -> u64 {
        self.shared.id
    }

    pub fn source(&self) -> &'static str {
        self.shared.source
    }

    pub fn live_sinks() -> usize {
        LIVE_SINKS.load(Ordering::Relaxed)
    }

    pub fn spec(&self) -> AudioSpec {
        self.spec
    }

    pub fn backend(&self) -> SinkBackend {
        *self
            .shared
            .backend_kind
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn start(&self) {
        let mut ctrl = self
            .shared
            .ctrl_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ctrl.running = true;
        self.shared.running.store(true, Ordering::SeqCst);
        self.shared.ctrl_cv.notify_all();
    }

    pub fn stop(&self) {
        {
            let mut ctrl = self
                .shared
                .ctrl_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            ctrl.running = false;
            self.shared.running.store(false, Ordering::SeqCst);
            self.shared.ctrl_cv.notify_all();
        }
        self.shared.on_stop();
    }

    pub fn reset(&self) {
        self.stop();
        self.shared
            .ring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.shared.frames_played.store(0, Ordering::Relaxed);
    }

    pub fn set_period_callback(&self, cb: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .shared
            .period_callback
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = cb;
    }

    pub fn is_running(&self) -> bool {
        self.shared
            .ctrl_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running
    }

    pub fn write_f32(&self, interleaved: &[f32]) -> usize {
        let written = self
            .shared
            .ring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .write_frames(interleaved);
        if written > 0 {
            self.shared.record_write(written as u64);
            self.shared.pw_write_epoch.fetch_add(1, Ordering::AcqRel);
            if self.native.is_some() {
                pw_native::notify_after_write();
            }
        }
        written
    }

    /// Zero-frame `GetBuffer(0)` calls and `AUDCLNT_E_BUFFER_TOO_LARGE` rejections are omitted.
    pub fn record_get_buffer(&self) {
        self.shared.record_get_buffer();
    }

    pub fn write_i16(&self, interleaved: &[i16]) -> usize {
        let ch = self.spec.channels as usize;
        let incoming = interleaved.len() / ch;
        if incoming == 0 {
            return 0;
        }
        let mut tmp = vec![0.0_f32; incoming * ch];
        convert_i16_to_f32(&interleaved[..incoming * ch], &mut tmp);
        self.write_f32(&tmp)
    }

    pub fn set_volume(&self, volume: f32) {
        let v = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.shared.volume_bits.store(v.to_bits(), Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.shared.volume_bits.load(Ordering::Relaxed))
    }

    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.shared.muted.load(Ordering::Relaxed)
    }

    pub fn padding_frames(&self) -> u32 {
        self.shared
            .ring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .available_read_frames() as u32
    }

    pub fn available_write_frames(&self) -> u32 {
        self.shared
            .ring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .available_write_frames() as u32
    }

    pub fn stats(&self) -> SinkStats {
        self.shared.stats_snapshot()
    }
}

impl Drop for AudioSink {
    fn drop(&mut self) {
        let stats = self.stats();
        let lifetime_ms = self.shared.opened_at.elapsed().as_millis() as u64;
        let callers = sink_callers();
        let live = LIVE_SINKS.fetch_sub(1, Ordering::Relaxed).saturating_sub(1);
        {
            let mut ctrl = self
                .shared
                .ctrl_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            ctrl.running = false;
            self.shared.running.store(false, Ordering::SeqCst);
            ctrl.shutdown = true;
            self.shared.ctrl_cv.notify_all();
        }
        self.native.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        tracing::info!(
            id = self.shared.id,
            source = %self.shared.source,
            backend = ?stats.backend,
            live,
            lifetime_ms,
            frames_written = stats.frames_written,
            frames_played = stats.frames_played,
            underruns = stats.underruns,
            wakes = stats.pacing.wakes,
            wake_interval_avg_us = stats.pacing.avg_wake_interval_us(),
            wake_interval_max_us = stats.pacing.wake_interval_us_max,
            get_buffer_calls = stats.pacing.get_buffer_calls,
            wake_to_get_buffer_avg_us = stats.pacing.avg_wake_to_get_buffer_us(),
            wake_to_get_buffer_max_us = stats.pacing.wake_to_get_buffer_us_max,
            wake_frames_min = stats.pacing.wake_frames_written_min,
            wake_frames_avg = stats.pacing.avg_wake_frames_written(),
            wake_frames_max = stats.pacing.wake_frames_written_max,
            wake_padding_min = stats.pacing.wake_padding_frames_min,
            wake_padding_avg = stats.pacing.avg_wake_padding_frames(),
            wake_padding_max = stats.pacing.wake_padding_frames_max,
            callers = %callers,
            "audio sink: closed"
        );
    }
}

pub(crate) mod pw_native;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_conversion_and_clamping() {
        assert_eq!(f32_to_i16(0.0), 0);
        assert_eq!(f32_to_i16(1.0), i16::MAX);
        assert_eq!(f32_to_i16(2.5), i16::MAX);
        assert_eq!(f32_to_i16(-1.0), i16::MIN);
        assert_eq!(f32_to_i16(-3.0), i16::MIN);
        assert_eq!(f32_to_i16(f32::NAN), 0);
        assert_eq!(f32_to_i16(f32::INFINITY), 0);

        let src_i16 = [-32768i16, -16384, 0, 16384, 32767];
        let mut f32_buf = [0.0f32; 5];
        convert_i16_to_f32(&src_i16, &mut f32_buf);
        assert!((f32_buf[0] - (-1.0)).abs() < 1e-6);
        assert!((f32_buf[1] - (-0.5)).abs() < 1e-6);
        assert_eq!(f32_buf[2], 0.0);
        assert!((f32_buf[3] - 0.5).abs() < 1e-6);
        assert!(f32_buf[4] > 0.9999);

        let mut roundtrip = [0i16; 5];
        convert_f32_to_i16(&f32_buf, &mut roundtrip);
        assert_eq!(roundtrip[0], i16::MIN);
        assert_eq!(roundtrip[2], 0);
        assert!((roundtrip[3] - 16384).abs() <= 1);
        assert!((roundtrip[4] - 32767).abs() <= 1);
    }

    #[test]
    fn channel_remapping_mono_stereo_surround() {
        let mono = [0.25f32, -0.75];
        let mut stereo = [0.0f32; 4];
        assert_eq!(remap_channels_f32(&mono, 1, &mut stereo, 2), 2);
        assert_eq!(stereo, [0.25, 0.25, -0.75, -0.75]);

        let mut back_mono = [0.0f32; 2];
        assert_eq!(remap_channels_f32(&[0.2, 0.6, -0.4, 0.4], 2, &mut back_mono, 1), 2);
        assert!((back_mono[0] - 0.4).abs() < 1e-6);
        assert!(back_mono[1].abs() < 1e-6);

        let surround_51 = [0.2f32, 0.3, 0.4, 0.9, 0.1, 0.2];
        let mut downmix = [0.0f32; 2];
        assert_eq!(remap_channels_f32(&surround_51, 6, &mut downmix, 2), 1);
        let expected_l = 0.2 + std::f32::consts::FRAC_1_SQRT_2 * (0.4 + 0.1);
        let expected_r = 0.3 + std::f32::consts::FRAC_1_SQRT_2 * (0.4 + 0.2);
        assert!((downmix[0] - expected_l).abs() < 1e-6);
        assert!((downmix[1] - expected_r).abs() < 1e-6);
    }

    #[test]
    fn ring_buffer_wraps_and_tracks_underruns() {
        let mut ring = PcmRing::new(4, 2);
        assert_eq!(ring.available_write_frames(), 4);
        assert_eq!(ring.available_read_frames(), 0);

        let w = ring.write_frames(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(w, 3);
        assert_eq!(ring.available_read_frames(), 3);
        assert_eq!(ring.available_write_frames(), 1);

        let mut out = [0.0f32; 4];
        assert_eq!(ring.read_frames(&mut out), 2);
        assert_eq!(out, [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(ring.underruns(), 0);

        let w2 = ring.write_frames(&[7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 99.0, 99.0]);
        assert_eq!(w2, 3);
        assert_eq!(ring.available_read_frames(), 4);

        let mut all = [0.0f32; 8];
        assert_eq!(ring.read_frames(&mut all), 4);
        assert_eq!(all, [5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0]);

        let mut empty = [1.0f32; 4];
        assert_eq!(ring.read_frames(&mut empty), 0);
        assert_eq!(empty, [0.0; 4]);
        assert_eq!(ring.underruns(), 1);
    }
}
