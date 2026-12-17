//! Counting is relaxed atomics into fixed arrays: no lock, no allocation on an audio path.

use std::fmt::Write;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

const R: Ordering = Ordering::Relaxed;

const ON: bool = cfg!(feature = "diagnostics");

/// Pitch buckets. The title writes a pitch as a rate in Hz, not a ratio: a native tour's process
/// commands all carry 48000.0 (`apu.rs` decodes at 48 kHz), and its activates leave it 0.
const PITCH: [&str; 5] = ["48000", "0", "<48000", ">48000", "bad"];

pub(crate) fn pitch_bucket(p: f32) -> usize {
    match p {
        48_000.0 => 0,
        0.0 => 1,
        p if !p.is_finite() || p < 0.0 => 4,
        p if p < 48_000.0 => 2,
        _ => 3,
    }
}

const DSP_KINDS: usize = 9;
const DSP_OUTCOMES: [&str; 4] = ["done", "pass", "silent", "refused"];
pub(crate) const DSP_DONE: usize = 0;
pub(crate) const DSP_PASS: usize = 1;
pub(crate) const DSP_SILENT: usize = 2;
pub(crate) const DSP_REFUSED: usize = 3;

const SHAPE: usize = 65;

const FORMATS: usize = 8;

pub(crate) const XAUDIO2_REFUSALS: [&str; 3] = ["format", "effects", "wma"];
pub(crate) const REFUSED_FORMAT: usize = 0;
pub(crate) const REFUSED_EFFECTS: usize = 1;
pub(crate) const REFUSED_WMA: usize = 2;

static PITCH_START: [AtomicU64; PITCH.len()] = [const { AtomicU64::new(0) }; PITCH.len()];
static PITCH_TARGET: [AtomicU64; PITCH.len()] = [const { AtomicU64::new(0) }; PITCH.len()];
static PITCH_RAMPS: AtomicU64 = AtomicU64::new(0);
static DSP: [[[AtomicU64; 3]; DSP_KINDS]; DSP_OUTCOMES.len()] =
    [const { [const { [const { AtomicU64::new(0) }; 3] }; DSP_KINDS] }; DSP_OUTCOMES.len()];
static DSP_OPTIONS: [AtomicU32; DSP_KINDS] = [const { AtomicU32::new(0) }; DSP_KINDS];
static DSP_BLOCKS_UNDONE: AtomicU64 = AtomicU64::new(0);
static SHAPE_DONE: [AtomicU64; SHAPE] = [const { AtomicU64::new(0) }; SHAPE];
static SHAPE_ACKED: [AtomicU64; SHAPE] = [const { AtomicU64::new(0) }; SHAPE];
static FORMAT_KEYS: [AtomicU64; FORMATS] = [const { AtomicU64::new(0) }; FORMATS];
static FORMAT_OPENS: [AtomicU64; FORMATS + 1] = [const { AtomicU64::new(0) }; FORMATS + 1];
static FORMAT_REFUSED: AtomicU64 = AtomicU64::new(0);
static XAUDIO2_CREATES: AtomicU64 = AtomicU64::new(0);
static XAUDIO2_FLAGS: AtomicU32 = AtomicU32::new(0);
static XAUDIO2_REFUSED: [AtomicU64; XAUDIO2_REFUSALS.len()] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn apu_activate(start_pitch: f32) {
    if !ON {
        return;
    }
    PITCH_START[pitch_bucket(start_pitch)].fetch_add(1, R);
}

pub(crate) fn apu_process(pitch_ramp: f32, target_pitch: f32) {
    if !ON {
        return;
    }
    PITCH_TARGET[pitch_bucket(target_pitch)].fetch_add(1, R);
    if pitch_ramp != 0.0 {
        PITCH_RAMPS.fetch_add(1, R);
    }
}

fn channel_class(channels: u32) -> usize {
    match channels {
        1 => 0,
        2 => 1,
        _ => 2,
    }
}

pub(crate) fn dsp_activate(kind: u32, options: u32, channels: u32, outcome: usize) {
    if !ON {
        return;
    }
    let k = (kind as usize).min(DSP_KINDS - 1);
    DSP[outcome][k][channel_class(channels)].fetch_add(1, R);
    DSP_OPTIONS[k].fetch_or(options, R);
}

pub(crate) fn dsp_block_undone() {
    if !ON {
        return;
    }
    DSP_BLOCKS_UNDONE.fetch_add(1, R);
}

pub(crate) fn shape(command: u32, done: bool) {
    if !ON {
        return;
    }
    let table = if done { &SHAPE_DONE } else { &SHAPE_ACKED };
    table[(command as usize).min(SHAPE - 1)].fetch_add(1, R);
}

pub(crate) fn wasapi_format(encoding: u64, channels: u16, rate: u32, exclusive: bool) -> u64 {
    encoding << 48 | u64::from(exclusive) << 56 | u64::from(channels) << 32 | u64::from(rate)
}

pub(crate) fn wasapi_open(format: u64) {
    if !ON {
        return;
    }
    for (i, key) in FORMAT_KEYS.iter().enumerate() {
        let k = match key.compare_exchange(0, format, R, R) {
            Ok(_) => format,
            Err(k) => k,
        };
        if k == format {
            FORMAT_OPENS[i].fetch_add(1, R);
            return;
        }
    }
    FORMAT_OPENS[FORMATS].fetch_add(1, R);
}

pub(crate) fn wasapi_refused() {
    if !ON {
        return;
    }
    FORMAT_REFUSED.fetch_add(1, R);
}

pub(crate) fn xaudio2_create(flags: u32) {
    if !ON {
        return;
    }
    XAUDIO2_CREATES.fetch_add(1, R);
    XAUDIO2_FLAGS.fetch_or(flags, R);
}

pub(crate) fn xaudio2_refuse(why: usize) {
    if !ON {
        return;
    }
    XAUDIO2_REFUSED[why].fetch_add(1, R);
}

pub(crate) fn xaudio2_refused() -> u64 {
    XAUDIO2_REFUSED.iter().map(|c| c.load(R)).sum()
}

#[derive(Default)]
struct Counts {
    pitch_start: [u64; PITCH.len()],
    pitch_target: [u64; PITCH.len()],
    pitch_ramps: u64,
    dsp: [[[u64; 3]; DSP_KINDS]; DSP_OUTCOMES.len()],
    dsp_options: [u32; DSP_KINDS],
    dsp_blocks_undone: u64,
    shape_done: Vec<u64>,
    shape_acked: Vec<u64>,
    formats: Vec<(u64, u64)>,
    formats_other: u64,
    wasapi_refused: u64,
    xaudio2_creates: u64,
    xaudio2_flags: u32,
    xaudio2_refused: [u64; XAUDIO2_REFUSALS.len()],
}

fn load<const N: usize>(a: &[AtomicU64; N]) -> [u64; N] {
    std::array::from_fn(|i| a[i].load(R))
}

fn counts() -> Counts {
    Counts {
        pitch_start: load(&PITCH_START),
        pitch_target: load(&PITCH_TARGET),
        pitch_ramps: PITCH_RAMPS.load(R),
        dsp: std::array::from_fn(|o| std::array::from_fn(|k| load(&DSP[o][k]))),
        dsp_options: std::array::from_fn(|k| DSP_OPTIONS[k].load(R)),
        dsp_blocks_undone: DSP_BLOCKS_UNDONE.load(R),
        shape_done: load(&SHAPE_DONE).to_vec(),
        shape_acked: load(&SHAPE_ACKED).to_vec(),
        formats: (0..FORMATS)
            .map(|i| (FORMAT_KEYS[i].load(R), FORMAT_OPENS[i].load(R)))
            .filter(|&(k, _)| k != 0)
            .collect(),
        formats_other: FORMAT_OPENS[FORMATS].load(R),
        wasapi_refused: FORMAT_REFUSED.load(R),
        xaudio2_creates: XAUDIO2_CREATES.load(R),
        xaudio2_flags: XAUDIO2_FLAGS.load(R),
        xaudio2_refused: load(&XAUDIO2_REFUSED),
    }
}

fn list(pairs: impl IntoIterator<Item = (String, u64)>) -> String {
    let s = pairs
        .into_iter()
        .filter(|&(_, n)| n != 0)
        .map(|(k, n)| format!("{k}:{n}"))
        .collect::<Vec<_>>()
        .join(",");
    if s.is_empty() { "-".into() } else { s }
}

fn numbered(counts: &[u64]) -> String {
    let last = counts.len() - 1;
    list(counts.iter().enumerate().map(|(i, &n)| {
        (
            if i == last {
                "other".into()
            } else {
                i.to_string()
            },
            n,
        )
    }))
}

fn kind_name(k: usize) -> String {
    if k == DSP_KINDS - 1 {
        "*".into()
    } else {
        k.to_string()
    }
}

fn format_name(key: u64) -> String {
    let encoding = ["?", "f32", "i16", "i24", "i32"][((key >> 48 & 0xff) as usize).min(4)];
    let excl = if key >> 56 & 1 != 0 { "excl" } else { "" };
    format!(
        "{encoding}x{}@{}{excl}",
        key >> 32 & 0xffff,
        key & 0xffff_ffff
    )
}

fn line(presents: u64, c: &Counts) -> String {
    let pitch = |a: &[u64]| list(PITCH.iter().zip(a).map(|(k, &n)| (k.to_string(), n)));
    let dsp = |outcome: &[[u64; 3]; DSP_KINDS]| {
        list((0..DSP_KINDS).flat_map(|k| {
            (0..3).map(move |ch| {
                (
                    format!("{}c{}", kind_name(k), ["1", "2", "*"][ch]),
                    outcome[k][ch],
                )
            })
        }))
    };
    let options: Vec<String> = (0..DSP_KINDS)
        .filter(|&k| c.dsp_options[k] != 0)
        .map(|k| format!("{}:{:#x}", kind_name(k), c.dsp_options[k]))
        .collect();
    let options = if options.is_empty() {
        "-".into()
    } else {
        options.join(",")
    };
    let formats = list(
        c.formats
            .iter()
            .map(|&(k, n)| (format_name(k), n))
            .chain([("other".to_string(), c.formats_other)]),
    );
    let refused = c.xaudio2_refused.iter().sum::<u64>();
    let mut s = format!("sound: presents={presents}");
    let _ = write!(
        s,
        " pitch_start={} pitch_target={} pitch_ramps={}",
        pitch(&c.pitch_start),
        pitch(&c.pitch_target),
        c.pitch_ramps
    );
    let _ = write!(
        s,
        " dsp_done={} dsp_pass={} dsp_silent={} dsp_refused={} dsp_options={} dsp_blocks_undone={}",
        dsp(&c.dsp[DSP_DONE]),
        dsp(&c.dsp[DSP_PASS]),
        dsp(&c.dsp[DSP_SILENT]),
        dsp(&c.dsp[DSP_REFUSED]),
        options,
        c.dsp_blocks_undone
    );
    let _ = write!(
        s,
        " shape_done={} shape_acked={}",
        numbered(&c.shape_done),
        numbered(&c.shape_acked)
    );
    let _ = write!(s, " wasapi={formats} wasapi_refused={}", c.wasapi_refused);
    let _ = write!(
        s,
        " xaudio2_creates={} xaudio2_flags={:#x} xaudio2_refused={refused} xaudio2_refused_by={}",
        c.xaudio2_creates,
        c.xaudio2_flags,
        list(
            XAUDIO2_REFUSALS
                .iter()
                .zip(c.xaudio2_refused)
                .map(|(k, n)| (k.to_string(), n))
        )
    );
    s
}

pub fn log() {
    if !ON {
        return;
    }
    tracing::info!("{}", line(pengvin_gpu::presents(), &counts()));
}

pub fn start() {
    if !ON {
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = pengvin_linux::thread::spawn(
            pengvin_linux::thread::Class::Background,
            "sound census",
            0,
            || {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    log();
                }
            },
        );
    });
}
