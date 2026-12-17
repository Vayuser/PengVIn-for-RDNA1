//! Status block: second word is the ticket of the last completed command, fourth its result; the title checks it one block later and treats a late command as an overrun.
// shortcut: stereo and other transforms are not computed (short ones pass input through louder, the rest are silent), gains are ignored.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use pengvin_probe::Mutex;

mod convolve;

use super::audio::census;
use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;
const PASS_IR_FLOATS: u32 = 0x1_0000;
const PASS_GAIN: f32 = 5.0;

pub(crate) struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

#[derive(Clone, Copy)]
#[repr(C, packed)]
pub(crate) struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The title-readable block (`XDspActivate` hands out its address): word
/// layout unchanged, but written from worker threads once convolution runs
/// async, so the live words are atomics (same size and alignment as `u32`).
#[repr(C)]
pub(crate) struct Status {
    submitted: AtomicU32,
    completed: AtomicU32,
    reserved: u32,
    result: AtomicI32,
}

pub(crate) struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    passes: bool,
    convolver: Option<Box<convolve::Convolver>>,
    status: Box<Status>,
    /// Blocks queued and not yet run: deactivation waits for them.
    in_flight: AtomicU32,
}

#[repr(C)]
pub(crate) struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub(crate) extern "win64" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || !(1..=2).contains(&max_channels)
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::info!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub(crate) extern "win64" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected
    // once, after its streams.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub(crate) extern "win64" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        census::dsp_activate(desc.kind, desc.options, desc.channels, census::DSP_REFUSED);
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels, ir_floats) = (
        desc.kind,
        desc.options,
        desc.frames,
        desc.channels,
        desc.ir_floats,
    );
    let passes = kind == CONVOLUTION && ir_floats <= PASS_IR_FLOATS;
    let convolver = convolver(desc);
    let outcome = match (&convolver, passes) {
        (Some(_), _) => census::DSP_DONE,
        (None, true) => census::DSP_PASS,
        (None, false) => census::DSP_SILENT,
    };
    tracing::debug!(
        kind,
        options,
        frames,
        channels,
        ir_floats,
        passes,
        "audio DSP stream activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    census::dsp_activate(kind, options, channels, outcome);
    let new = Box::new(Stream {
        dsp,
        frames,
        channels,
        passes,
        convolver,
        status: Box::new(Status {
            submitted: AtomicU32::new(0),
            completed: AtomicU32::new(0),
            reserved: 0,
            result: AtomicI32::new(S_OK),
        }),
        in_flight: AtomicU32::new(0),
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(&*new.status);
        stream.write(Box::into_raw(new));
    }
    S_OK
}

pub(crate) extern "win64" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // Worker blocks still queued name this stream; drain them first.
    // SAFETY: made by `XDspActivate`; deactivated once, so no new block can
    // be submitted while this waits.
    let live = unsafe { &*stream };
    wait_until_none(&live.in_flight, "audio DSP");
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

fn convolver(desc: &StreamDesc) -> Option<Box<convolve::Convolver>> {
    let (kind, frames, channels, floats, ir) = (
        desc.kind,
        desc.frames,
        desc.channels,
        desc.ir_floats,
        desc.ir,
    );
    if kind != CONVOLUTION || channels != 1 || ir.is_null() || floats == 0 {
        return None;
    }
    let block = frames as usize;
    // The FFT is radix-2: the title was seen to use blocks of 1024 frames.
    if !block.is_power_of_two() {
        tracing::warn!(
            frames,
            "audio DSP convolution of a block size not a power of two: not convolved"
        );
        return None;
    }
    let fft = convolve::Fft::new(2 * block);
    let Some(response) = convolve::response(ir_floats(ir, floats), block, &fft) else {
        tracing::warn!(
            frames,
            floats,
            "audio DSP response in a layout not known: not convolved"
        );
        return None;
    };
    let convolver = convolve::Convolver::new(&response, block, fft);
    tracing::debug!(
        frames,
        floats,
        partitions = convolver.partitions(),
        "audio DSP convolution"
    );
    Some(Box::new(convolver))
}

fn asynchronous() -> bool {
    super::apu::asynchronous()
}

fn threads() -> usize {
    super::apu::threads_for(
        std::thread::available_parallelism().map_or(2, |n| n.get()),
        8,
        2,
    )
}

pub(crate) fn wait_until_none(count: &AtomicU32, what: &str) {
    let since = Instant::now();
    let mut said = false;
    while count.load(Ordering::Acquire) != 0 {
        if !said && since.elapsed() > Duration::from_secs(5) {
            said = true;
            tracing::error!(what, "audio: still waiting after 5 s for worker threads to drain");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

struct Job {
    stream: *const Stream,
    /// The block's input, copied at submit (the title may reuse its buffer
    /// as soon as the submit returns); `None` for a null input.
    input: Option<Vec<f32>>,
    output: *mut f32,
    ticket: u32,
}

// SAFETY: the stream outlives its blocks (deactivation drains `in_flight`),
// and `output` is the title's buffer for this block, held until completion
// is signalled through the status block.
unsafe impl Send for Job {}

fn workers() -> &'static [Mutex<Sender<Job>>] {
    static WORKERS: OnceLock<Vec<Mutex<Sender<Job>>>> = OnceLock::new();
    WORKERS.get_or_init(|| {
        (0..threads())
            .filter_map(|i| {
                let (tx, rx) = channel::<Job>();
                // Audio workers keep the `Class::Audio` priority — never
                // demote them onto a background/Io pool (crackling, the
                // standing `f57e5a4` lesson).
                pengvin_linux::thread::spawn(
                    pengvin_linux::thread::Class::Audio,
                    &format!("pengvin-dsp-{i}"),
                    0,
                    move || {
                        super::apu::flush_denormals();
                        while let Ok(job) = rx.recv() {
                            run(job);
                        }
                    },
                )
                .ok()
                .map(|_| Mutex::new(tx))
            })
            .collect()
    })
}

fn run(job: Job) {
    // SAFETY: deactivation drains `in_flight`, so the stream is live and
    // untouched by the title thread for the whole block.
    let stream = unsafe { &mut *job.stream.cast_mut() };
    let samples = (stream.frames * stream.channels) as usize;
    if let Some(convolver) = stream.convolver.as_mut() {
        // Every block is convolved, output buffer or not, to keep the tails.
        // Input is copied to scratch first: the title may name one buffer for both input and output.
        let scratch = convolver.input_scratch_mut();
        match &job.input {
            Some(input) => scratch.copy_from_slice(input),
            None => scratch.fill(0.0),
        }
        if job.output.is_null() {
            convolver.process_scratch(None);
        } else {
            // SAFETY: the title's output buffer holds one block.
            let output = unsafe { std::slice::from_raw_parts_mut(job.output, samples) };
            convolver.process_scratch(Some(output));
        }
    } else if !job.output.is_null() {
        census::dsp_block_undone();
        match &job.input {
            Some(input) if stream.passes => {
                unsafe {
                    std::ptr::copy(input.as_ptr(), job.output, samples);
                    for sample in std::slice::from_raw_parts_mut(job.output, samples) {
                        *sample = (*sample * PASS_GAIN).clamp(-1.0, 1.0);
                    }
                }
            }
            _ => {
                // SAFETY: the title's output buffer holds one block of the stream.
                unsafe { std::ptr::write_bytes(job.output, 0, samples) };
            }
        }
    }
    // The status block is read by title code on other threads; completion
    // of this block's ticket lands here, on the worker that ran it.
    stream.status.completed.store(job.ticket, Ordering::Relaxed);
    stream.in_flight.fetch_sub(1, Ordering::AcqRel);
}

pub(crate) extern "win64" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // Copy the block's input and take its ticket now, while the title's
    // buffers are certainly still the title's; the convolution itself runs
    // on the stream's worker (or inline when async is off).
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (input, output, next) = {
        let (live, wanted) = unsafe { (&*stream, &*command) };
        let samples = (live.frames * live.channels) as usize;
        let input = if wanted.input.is_null() {
            None
        } else {
            // SAFETY: the title's input buffer holds one block.
            Some(unsafe { std::slice::from_raw_parts(wanted.input, samples) }.to_vec())
        };
        let next = live.status.submitted.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        live.status.result.store(S_OK, Ordering::Relaxed);
        live.in_flight.fetch_add(1, Ordering::AcqRel);
        (input, wanted.output, next)
    };
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    let mut job = Some(Job {
        stream: stream.cast_const(),
        input,
        output,
        ticket: next,
    });
    // Shard by stream so a stream's blocks always run in submit order (the
    // convolver's tails depend on it); a failed send (or async off) runs
    // inline, as the synchronous form did.
    let mut sent = false;
    if asynchronous() {
        let workers = workers();
        if !workers.is_empty() {
            match workers[(stream as usize) % workers.len()]
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .send(job.take().unwrap())
            {
                Ok(()) => sent = true,
                Err(error) => job = Some(error.0),
            }
        }
    }
    if !sent {
        run(job.take().unwrap());
    }
    S_OK
}

fn ir_floats<'a>(ir: *const f32, floats: u32) -> &'a [f32] {
    // SAFETY: the title's impulse response of `floats` floats, readable
    // while its stream is active.
    unsafe { std::slice::from_raw_parts(ir, floats as usize) }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convolution_stream_as_the_title_drives_it() {
        let mut base = vec![0u8; 0x10_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                base.as_mut_ptr().cast(),
                0x10_0000,
                24,
                0x80,
                1,
                &mut dsp
            ),
            S_OK
        );
        let ir = vec![0f32; 0x800];
        let desc = StreamDesc {
            kind: CONVOLUTION,
            options: 2,
            frames: 0x400,
            channels: 2,
            ir_floats: 0x800,
            ir: ir.as_ptr(),
        };
        let (mut status, mut stream) = (std::ptr::null(), std::ptr::null_mut());
        assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
        let mut output = vec![1f32; 0x800];
        let input = vec![0.5f32; 0x800];
        let command = Command {
            gains: [1.0, 1.0],
            input: input.as_ptr(),
            output: output.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0;
        assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
        // SAFETY: the stream's status block.
        let (completed, result) = unsafe {
            (
                (*status).completed.load(Ordering::Relaxed),
                (*status).result.load(Ordering::Relaxed),
            )
        };
        assert_eq!((completed, result), (ticket, S_OK));
        assert!(output.iter().all(|&s| s == 1.0));
        assert_eq!(XDspDeactivate(stream), S_OK);

        let bad = StreamDesc {
            channels: 1,
            ..desc
        };
        assert_eq!(
            XDspActivate(dsp, &bad, &mut status, &mut stream),
            E_INVALIDARG
        );
        let transform = StreamDesc {
            kind: 2,
            options: 0,
            channels: 1,
            ir_floats: 0,
            ir: std::ptr::null(),
            ..desc
        };
        assert_eq!(
            XDspActivate(dsp, &transform, &mut status, &mut stream),
            S_OK
        );
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn a_block_without_an_output_buffer_still_reaches_the_tail() {
        let mut base = vec![0u8; 0x10_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                base.as_mut_ptr().cast(),
                0x10_0000,
                30,
                0x80,
                1,
                &mut dsp
            ),
            S_OK
        );
        let block = 0x400;
        let h: Vec<f32> = (0..1500)
            .map(|i| (i as f32 * 0.3).sin() * (-(i as f32) / 300.0).exp())
            .collect();
        let ir = convolve::stored(&h, block);
        let desc = StreamDesc {
            kind: CONVOLUTION,
            options: 0,
            frames: block as u32,
            channels: 1,
            ir_floats: ir.len() as u32,
            ir: ir.as_ptr(),
        };
        let (mut status, mut stream) = (std::ptr::null(), std::ptr::null_mut());
        assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
        let mut impulse = vec![0f32; block];
        impulse[0] = 1.0;
        let first = Command {
            gains: [1.0, 1.0],
            input: impulse.as_ptr(),
            output: std::ptr::null_mut(),
            reserved: 0,
        };
        let mut ticket = 0;
        assert_eq!(XDspSubmitCommand(stream, &first, &mut ticket), S_OK);
        let (silence, mut output) = (vec![0f32; block], vec![0f32; block]);
        let second = Command {
            gains: [1.0, 1.0],
            input: silence.as_ptr(),
            output: output.as_mut_ptr(),
            reserved: 0,
        };
        assert_eq!(XDspSubmitCommand(stream, &second, &mut ticket), S_OK);
        assert_eq!(ticket, 2);
        let err = output
            .iter()
            .zip(&h[block..])
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        assert!(err < 1e-2, "largest error {err}");
        assert!(output.iter().any(|s| s.abs() > 0.01));
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn a_mono_convolution_gives_its_response_for_an_impulse() {
        let mut base = vec![0u8; 0x10_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                base.as_mut_ptr().cast(),
                0x10_0000,
                30,
                0x80,
                1,
                &mut dsp
            ),
            S_OK
        );
        let block = 0x400;
        let h: Vec<f32> = (0..1500)
            .map(|i| (i as f32 * 0.3).sin() * (-(i as f32) / 300.0).exp())
            .collect();
        let ir = convolve::stored(&h, block);
        let desc = StreamDesc {
            kind: CONVOLUTION,
            options: 0,
            frames: block as u32,
            channels: 1,
            ir_floats: ir.len() as u32,
            ir: ir.as_ptr(),
        };
        let (mut status, mut stream) = (std::ptr::null(), std::ptr::null_mut());
        assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
        let mut got = Vec::new();
        for n in 0..2 {
            let mut buffer = vec![0f32; block];
            buffer[0] = if n == 0 { 1.0 } else { 0.0 };
            let mut output = vec![0f32; block];
            let out = if n == 0 {
                output.as_mut_ptr()
            } else {
                buffer.as_mut_ptr()
            };
            let command = Command {
                gains: [1.0, 1.0],
                input: buffer.as_ptr(),
                output: out,
                reserved: 0,
            };
            let mut ticket = 0;
            assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
            got.extend(if n == 0 { output } else { buffer });
        }
        let err = got
            .iter()
            .zip(&h)
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        assert!(err < 1e-2, "largest error {err}");
        assert!(got[1500..].iter().all(|s| s.abs() < 1e-2));
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }
}
