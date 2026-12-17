//! The console's audio decoder (`xapu.dll`): commands decode on threads of ours while the title goes on, as on the console's audio processor, and results dequeue in command order.
#![allow(non_snake_case)]

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use pengvin_probe::Mutex;

use opus_pure::OpusDecoder;

use super::audio::xaudio2::title_in;
use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK, put};
use crate::{HleModule, hle_export};

mod event {
    use pengvin_win32::sync::{CloseHandle, CreateEventW, FALSE, HANDLE, SetEvent};

    pub(super) type Handle = HANDLE;

    /// An unnamed auto-reset event of ours, closed when dropped; kept as the number its handle
    /// is, which any thread may use.
    pub(super) struct Event(usize);

    impl Event {
        pub(super) fn create() -> Option<Event> {
            // SAFETY: `lpName` is null, which `CreateEventW` allows (an unnamed event).
            let handle = unsafe { CreateEventW(std::ptr::null(), FALSE, FALSE, std::ptr::null()) };
            (!handle.is_null()).then(|| Event(handle as usize))
        }

        pub(super) fn handle(&self) -> Handle {
            self.0 as Handle
        }

        pub(super) fn signal(&self) {
            let _ = SetEvent(self.handle());
        }
    }

    impl Drop for Event {
        fn drop(&mut self) {
            let _ = CloseHandle(self.handle());
        }
    }
}

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

const DECODE_OPUS: u32 = 1;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

const SIGNAL: u32 = 1;
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

const MAX_FRAMES: usize = 5760;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub(crate) struct ConnectOutput {
    memory: *mut c_void,
    result_event: event::Handle,
}

#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub(crate) struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

/// What the title dequeues; `output` and `input` are the title's addresses its command gave,
/// carried through as numbers.
#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub(crate) struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: usize,
    pitch: f32,
    input_length: u32,
    input: usize,
}

/// Which Opus decoder a stream runs: the reference libopus float decoder by
/// default (`PENGVIN_OPUS=lib`), or pure-Rust `opus-pure` (`PENGVIN_OPUS=pure`).
/// Both decode the same bitstream; the pure decoder is the fallback for
/// targets without the vendored C build and the escape hatch for A/B.
enum Decoder {
    Lib(larp_opus::Decoder),
    Pure(OpusDecoder),
}

impl Decoder {
    fn new(channels: usize) -> Result<Decoder, String> {
        if use_libopus() {
            match larp_opus::Decoder::new(48_000, channels) {
                Ok(d) => return Ok(Decoder::Lib(d)),
                Err(error) => {
                    tracing::warn!(?error, "libopus decoder creation failed; falling back to opus-pure")
                }
            }
        }
        OpusDecoder::new(48_000, channels)
            .map(Decoder::Pure)
            .map_err(|_| "opus-pure decoder creation failed".to_string())
    }

    fn decode(&mut self, packet: &[u8], max_frames: usize, pcm: &mut [f32]) -> Result<usize, ()> {
        match self {
            Decoder::Lib(d) => d.decode(packet, max_frames, pcm).map_err(|_| ()),
            Decoder::Pure(d) => d.decode(packet, max_frames, pcm).map_err(|_| ()),
        }
    }

    fn channels(&self) -> usize {
        match self {
            Decoder::Lib(d) => d.channels(),
            Decoder::Pure(d) => d.channels(),
        }
    }

    fn reset_state(&mut self) {
        match self {
            Decoder::Lib(d) => {
                let _ = d.reset_state();
            }
            Decoder::Pure(d) => {
                let _ = d.reset_state();
            }
        }
    }
}

/// Whether the reference libopus decoder is used (default on; `PENGVIN_OPUS`
/// of `pure`, `opus-pure` or `0` forces the pure-Rust decoder).
fn use_libopus() -> bool {
    static USE: OnceLock<bool> = OnceLock::new();
    *USE.get_or_init(|| {
        let on = !matches!(
            std::env::var("PENGVIN_OPUS").as_deref().map(str::trim),
            Ok("pure" | "opus-pure" | "0")
        );
        if on {
            tracing::info!("audio decoder: packets decoded with libopus (set PENGVIN_OPUS=pure for opus-pure)");
        }
        on
    })
}

/// `PENGVIN_AUDIO_ASYNC` (default on): run Opus decode on dedicated
/// `Class::Audio` threads off the title's audio thread. `0` (and `cfg(test)`)
/// runs commands inline on the enqueueing thread, for A/B and determinism.
pub(crate) fn asynchronous() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !cfg!(test) && std::env::var("PENGVIN_AUDIO_ASYNC").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "audio: Opus decode on dedicated threads (PENGVIN_AUDIO_ASYNC)");
        on
    })
}

pub(crate) fn threads_for(cpus: usize, per: usize, most: usize) -> usize {
    (cpus / per).clamp(1, most)
}

/// Worker-thread float mode: flush denormals (MXCSR FTZ+DAZ) on x86-64, as
/// the console's float mode does, so subnormal samples in the title's mixer
/// and decoder do not crawl. `PENGVIN_DENORMALS=keep` is the A/B hatch.
/// Applied once at audio worker threads' start — never on the title thread.
pub(crate) fn flush_denormals() {
    static KEEP: OnceLock<bool> = OnceLock::new();
    let keep = *KEEP.get_or_init(|| {
        std::env::var("PENGVIN_DENORMALS").as_deref().map(str::trim) == Ok("keep")
    });
    if keep {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let mut mxcsr: u32 = 0;
        core::arch::asm!("stmxcsr [{p}]", p = in(reg) &mut mxcsr, options(nostack));
        mxcsr |= 0x0040 | 0x8000;
        core::arch::asm!("ldmxcsr [{p}]", p = in(reg) &mxcsr, options(nostack));
    }
}

thread_local! {
    static PCM: RefCell<Vec<f32>> = const { RefCell::new(Vec::new()) };
}

/// One queued command's eventual result, pushed at enqueue so results keep
/// command order; the dequeue only takes a slot its worker has finished.
struct Slot {
    done: AtomicBool,
    result: Mutex<ApuResult>,
}

impl Slot {
    fn new(result: ApuResult) -> Slot {
        Slot {
            done: AtomicBool::new(false),
            result: Mutex::new(result),
        }
    }

    fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }
}

enum Command {
    Activate { channels: u32 },
    Deactivate,
    Reset,
    Notify,
    Process(Process),
}

struct Job {
    connection: Arc<Connection>,
    stream: usize,
    signal: bool,
    command: Command,
    slot: Arc<Slot>,
}

// SAFETY: `Process` carries title buffer addresses in connection memory,
// which lives until disconnect drains `in_flight` to zero (every job holds
// an `Arc<Connection>`, so the memory outlives the job regardless).
unsafe impl Send for Job {}

fn workers() -> &'static [Mutex<Sender<Job>>] {
    static WORKERS: OnceLock<Vec<Mutex<Sender<Job>>>> = OnceLock::new();
    WORKERS.get_or_init(|| {
        let count = threads_for(
            std::thread::available_parallelism().map_or(4, |n| n.get()),
            4,
            4,
        );
        (0..count)
            .filter_map(|i| {
                let (tx, rx) = channel::<Job>();
                // Audio workers keep the `Class::Audio` priority — never
                // demote them onto a background/Io pool (crackling, the
                // standing `f57e5a4` lesson).
                pengvin_linux::thread::spawn(
                    pengvin_linux::thread::Class::Audio,
                    &format!("pengvin-apu-{i}"),
                    0,
                    move || {
                        flush_denormals();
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
    let Job {
        connection,
        stream,
        signal,
        command,
        slot,
    } = job;
    let before = *slot.result.lock().unwrap_or_else(|e| e.into_inner());
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        execute(&connection, stream, command, before)
    }));
    let result = ran.unwrap_or_else(|_| {
        tracing::error!(stream, "audio decoder: a command panicked; stream deactivated");
        *connection.streams[stream].lock().unwrap_or_else(|e| e.into_inner()) = None;
        ApuResult {
            error: E_FAIL,
            ..before
        }
    });
    *slot.result.lock().unwrap_or_else(|e| e.into_inner()) = result;
    slot.done.store(true, Ordering::Release);
    if signal
        && let Some(event) = &connection.event
    {
        event.signal();
    }
    connection.in_flight.fetch_sub(1, Ordering::AcqRel);
}

fn execute(
    connection: &Connection,
    stream: usize,
    command: Command,
    before: ApuResult,
) -> ApuResult {
    let mut result = before;
    let mut decoder = connection.streams[stream]
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match command {
        Command::Activate { channels } => {
            tracing::debug!(stream, channels, "Opus stream activated");
            result.error = if decoder.is_some() {
                ALREADY_ACTIVE
            } else if !(1..=2).contains(&channels) {
                E_INVALIDARG
            } else {
                match Decoder::new(channels as usize) {
                    Ok(d) => {
                        *decoder = Some(d);
                        S_OK
                    }
                    Err(_) => E_INVALIDARG,
                }
            };
        }
        Command::Deactivate => *decoder = None,
        Command::Reset => {
            if let Some(d) = decoder.as_mut() {
                d.reset_state();
            }
        }
        Command::Notify => {}
        Command::Process(command) => {
            PCM.with_borrow_mut(|pcm| match decoder.as_mut() {
                Some(d) => process(d, pcm, connection.options, &command, &mut result),
                None => result.error = INVALID_STREAM,
            });
        }
    }
    result
}

/// One connection: the memory the title's packets and output live in (16-byte aligned, as the
/// console's is), freed with the connection, and its result event, closed with it.
pub(crate) struct Connection {
    shared: Arc<Shared>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        lock(&self.shared).decoders.clear();
        self.shared.made.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// The memory the title's packets and output live in (16-byte aligned, as the console's is) and
/// the result event, held while a decoder thread still works for the connection.
struct Shared {
    memory: Vec<u128>,
    memory_bytes: usize,
    per_stream: u32,
    event: Option<event::Event>,
    options: u32,
    per_stream: u32,
    /// One decoder per stream, each behind its own lock so one stream's
    /// decode never waits on another's; jobs for a stream run in order.
    streams: Vec<Mutex<Option<Decoder>>>,
    /// Commands queued and not yet run: disconnecting waits for them.
    in_flight: AtomicU32,
    state: Mutex<State>,
}

struct State {
    queued: Vec<u32>,
    results: VecDeque<Arc<Slot>>,
    commands: u32,
    dequeued: u32,
}

/// A queued command's result, made by its decoder thread.
struct Slot {
    result: ApuResult,
    made: bool,
}

/// The console decodes on its audio processor while the title goes on; here a few threads of
/// ours do, each taking the streams that fall to it, so a stream's commands run in order.
const DECODERS: usize = 2;

/// A command for a decoder thread: where its result goes and what to do.
struct Job {
    seq: u64,
    id: CommandId,
    work: Work,
}

enum Work {
    Activate(u32),
    Deactivate,
    Reset,
    Notify,
    Process(Process),
}

// SAFETY: a `Process` carries the title's addresses in the connection memory, which `Shared`
// keeps for as long as a decoder thread holds it.
unsafe impl Send for Job {}

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, State> {
    shared.state.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn publish(&self, mut state: std::sync::MutexGuard<'_, State>) {
        let before = state.ready;
        let mut signal = false;
        while let Some(slot) = state.results.get(state.ready).filter(|slot| slot.made) {
            signal |= slot.result.id.options & SIGNAL != 0;
            state.ready += 1;
        }
        if state.ready == before {
            return;
        }
        drop(state);
        self.made.notify_all();
        if signal && let Some(event) = &self.event {
            event.signal();
        }
    }

    fn fail_decoder(&self, lane: usize) {
        let mut state = lock(self);
        for slot in &mut state.results {
            if !slot.made && slot.result.id.stream as usize % DECODERS == lane {
                slot.result.error = E_FAIL;
                slot.made = true;
            }
        }
        self.publish(state);
    }

    fn contains(&self, ptr: *const u8, len: u32) -> bool {
        let offset = ptr.addr().wrapping_sub(self.memory.as_ptr().addr());
        offset.saturating_add(len as usize) <= self.memory_bytes
    }
}

fn decode_streams(shared: &Shared, streams: usize, jobs: mpsc::Receiver<Job>) {
    let mut decoders: Vec<Option<OpusDecoder>> = (0..streams).map(|_| None).collect();
    let mut pcm_scratch = Vec::new();
    for Job { seq, id, work } in jobs {
        let decoder = &mut decoders[id.stream as usize / DECODERS];
        let mut result = ApuResult {
            id,
            pitch: 1.0,
            ..ApuResult::default()
        };
        match work {
            Work::Activate(channels) => {
                result.error = if decoder.is_some() {
                    ALREADY_ACTIVE
                } else if !(1..=2).contains(&channels) {
                    E_INVALIDARG
                } else {
                    match OpusDecoder::new(48_000, channels as usize) {
                        Ok(d) => {
                            *decoder = Some(d);
                            S_OK
                        }
                        Err(_) => E_INVALIDARG,
                    }
                };
            }
            Work::Deactivate => *decoder = None,
            Work::Reset => {
                if let Some(d) = decoder {
                    let _ = d.reset_state();
                }
            }
            Work::Notify => {}
            Work::Process(command) => match decoder {
                Some(d) => process(d, &mut pcm_scratch, shared, &command, &mut result),
                None => result.error = INVALID_STREAM,
            },
        }
        let mut state = lock(shared);
        let at = (seq - state.first) as usize;
        state.results[at] = Slot { result, made: true };
        shared.publish(state);
    }
}

/// Every connection the title holds, by the handle it was given. A handle is a number we
/// generate and never reuse, not an address: a call is answered from here, so a disconnected
/// or foreign handle is refused for the rest of the process rather than read.
static CONNECTIONS: Mutex<BTreeMap<usize, Connection>> = Mutex::new(BTreeMap::new());

fn connections() -> pengvin_probe::MutexGuard<'static, BTreeMap<usize, Connection>> {
    CONNECTIONS.lock().unwrap_or_else(|e| e.into_inner())
}

fn connection(handle: *mut Connection) -> Option<Arc<Shared>> {
    connections()
        .get(&(handle as usize))
        .map(|c| Arc::clone(&c.shared))
}

pub(crate) extern "win64" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    if output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    let Some(input) = title_in(input) else {
        return E_INVALIDARG;
    };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    if input.process != DECODE_OPUS {
        // shortcut: rate conversion (decode-convert, PCM convert) is not
        // implemented; add a resampler if a title connects for it.
        tracing::warn!(
            process = input.process,
            "audio decoder: processing kind not implemented"
        );
        return E_NOTIMPL;
    }
    if input.frames_per_output != 0 {
        return E_INVALIDARG;
    }
    let words = (input.memory as usize).div_ceil(size_of::<u128>());
    let mut memory = Vec::new();
    if memory.try_reserve_exact(words).is_err() {
        return E_OUTOFMEMORY;
    }
    memory.resize(words, 0u128);
    let event = if input.options & RESULT_EVENT != 0 {
        let Some(event) = event::Event::create() else {
            return E_OUTOFMEMORY;
        };
        Some(event)
    } else {
        None
    };
    let streams = input.streams as usize;
    tracing::info!(
        streams,
        memory = input.memory,
        options = input.options,
        "audio decoder connected"
    );
    let memory_at = memory.as_mut_ptr().cast();
    let result_event = event
        .as_ref()
        .map_or(std::ptr::null_mut(), event::Event::handle);
    let shared = Arc::new(Shared {
        memory,
        memory_bytes: input.memory as usize,
        per_stream: input.commands_per_stream,
        event,
        options: input.options,
        per_stream: input.commands_per_stream,
        streams: (0..streams).map(|_| Mutex::new(None)).collect(),
        in_flight: AtomicU32::new(0),
        state: Mutex::new(State {
            queued: vec![0; streams],
            results: VecDeque::with_capacity(streams.min(64)),
            commands: 0,
            dequeued: 0,
        }),
        made: std::sync::Condvar::new(),
    });
    let mut connection = Connection {
        shared,
        workers: Vec::with_capacity(DECODERS),
    };
    for i in 0..DECODERS.min(streams) {
        let (sender, jobs) = mpsc::channel();
        let shared = Arc::clone(&connection.shared);
        let count = (streams - i).div_ceil(DECODERS);
        let worker = std::thread::Builder::new()
            .name(format!("pengvin-apu-{i}"))
            .spawn(move || {
                if std::panic::catch_unwind(|| decode_streams(&shared, count, jobs)).is_err() {
                    shared.fail_decoder(i);
                }
            });
        let Ok(worker) = worker else {
            return E_OUTOFMEMORY;
        };
        connection.workers.push(worker);
        lock(&connection.shared).decoders.push(sender);
    }
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    connections().insert(id, connection);
    let at = std::ptr::without_provenance_mut::<Connection>(id);
    put(
        output,
        ConnectOutput {
            memory: memory_at,
            result_event,
        },
    );
    put(handle, at)
}

pub(crate) extern "win64" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    // The memory and the event go with the last reference, a call in flight's or this one.
    match connections().remove(&(handle as usize)) {
        Some(connection) => {
            // Jobs still queued write into this connection's memory; wait
            // for them to drain before the handle is gone for good.
            let since = Instant::now();
            let mut said = false;
            while connection.in_flight.load(Ordering::Acquire) != 0 {
                if !said && since.elapsed() > Duration::from_secs(5) {
                    said = true;
                    tracing::error!("audio decoder: still waiting after 5 s for decode workers to drain");
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            S_OK
        }
        None => E_INVALIDARG,
    }
}

pub(crate) extern "win64" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    let Some(shared) = connection(handle) else {
        return E_INVALIDARG;
    };
    let mut state = lock(&shared);
    if state.decoders.is_empty() {
        return E_INVALIDARG;
    }
    // Every command starts with an id.
    let Some(id) = title_in(command) else {
        return E_INVALIDARG;
    };
    let stream = id.stream as usize;
    // Parse the command and reserve its result slot under the state lock, in
    // the same order of refusals as the synchronous form; the decode itself
    // runs later, on the stream's worker (or inline when async is off).
    let (queued_command, slot) = {
        let mut state = lock(&connection);
        if stream >= connection.streams.len() {
            return INVALID_STREAM;
        }
        if state.queued[stream] >= connection.per_stream {
            return QUEUE_FULL;
        }
        let queued_command = match id.kind {
            ACTIVATE => {
                // An activate command is this struct.
                let Some(activate) = title_in(command.cast::<Activate>()) else {
                    return E_INVALIDARG;
                };
                super::audio::census::apu_activate(activate.start_pitch);
                Command::Activate {
                    channels: activate.channels,
                }
            }
            DEACTIVATE => Command::Deactivate,
            RESET => Command::Reset,
            NOTIFY => Command::Notify,
            PROCESS => {
                // A process command is this struct.
                let Some(command) = title_in(command.cast::<Process>()) else {
                    return E_INVALIDARG;
                };
                super::audio::census::apu_process(command.pitch_ramp, command.target_pitch);
                Command::Process(command)
            }
            _ => return INVALID_COMMAND,
        };
        let slot = Arc::new(Slot::new(ApuResult {
            id,
            pitch: 1.0,
            ..ApuResult::default()
        }));
        state.queued[stream] += 1;
        state.commands = state.commands.wrapping_add(1);
        state.results.push_back(slot.clone());
        // An optional out parameter: null is no error.
        put(total, state.commands);
        (queued_command, slot)
    };
    connection.in_flight.fetch_add(1, Ordering::AcqRel);
    let mut job = Some(Job {
        connection: connection.clone(),
        stream,
        signal: id.options & SIGNAL != 0,
        command: queued_command,
        slot,
    });
    // Shard by stream so a stream's commands always run in enqueue order;
    // a failed send (or async off) runs inline, as the synchronous form did.
    let mut sent = false;
    if asynchronous() {
        let workers = workers();
        if !workers.is_empty() {
            match workers[stream % workers.len()]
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

fn process(
    decoder: &mut Decoder,
    pcm_scratch: &mut Vec<f32>,
    shared: &Shared,
    command: &Process,
    result: &mut ApuResult,
) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input as usize;
    result.input_length = input_length;
    result.output = output as usize;
    if input_length == 0
        || !shared.contains(input, input_length)
        || !shared.contains(output, output_length)
    {
        result.error = E_INVALIDARG;
        return;
    }
    // SAFETY: the title's packet in its connection memory.
    let packet = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
    let pkt_frames = opus_pure::packet::samples(packet, 48_000).ok();
    let deinterleaved = shared.options & DEINTERLEAVED_OUTPUT != 0 && channels == 2;

    #[cfg(target_endian = "little")]
    if let Some(pf) = pkt_frames {
        let req_bytes = pf * channels * 4;
        let in_start = input as usize;
        let in_end = in_start.saturating_add(input_length as usize);
        let out_start = output as usize;
        let out_end = out_start.saturating_add(req_bytes);
        let non_overlapping = out_end <= in_start || in_end <= out_start;
        if !deinterleaved
            && command.first_frame == 0
            && (command.frame_count as usize) >= pf
            && (output_length as usize) >= req_bytes
            && out_start.is_multiple_of(std::mem::align_of::<f32>())
            && non_overlapping
        {
            // SAFETY: `output` is non-null, 4-byte aligned, non-overlapping with `packet`,
            // and holds at least `pf * channels` f32s (`req_bytes <= output_length`).
            let out_f32 =
                unsafe { std::slice::from_raw_parts_mut(output.cast::<f32>(), pf * channels) };
            let decoded = match decoder.decode(packet, pf, out_f32) {
                Ok(n) => n,
                Err(_) => {
                    result.error = BAD_PACKET;
                    return;
                }
            };
            result.frames = decoded as u32;
            result.output_length = (decoded * channels * 4) as u32;
            return;
        }
    }

    let req_frames = pkt_frames.unwrap_or(MAX_FRAMES);
    let need = req_frames * channels;
    if pcm_scratch.len() < need {
        pcm_scratch.resize(need, 0.0);
    }
    let decoded = match decoder.decode(packet, req_frames, &mut pcm_scratch[..need]) {
        Ok(n) => n,
        Err(_) => {
            result.error = BAD_PACKET;
            return;
        }
    };
    let first = (command.first_frame as usize).min(decoded);
    let frames = (decoded - first)
        .min(command.frame_count as usize)
        .min(output_length as usize / (4 * channels));
    let kept = &pcm_scratch[first * channels..(first + frames) * channels];
    let bytes = frames * channels * 4;
    if bytes > 0 {
        if deinterleaved {
            // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
            // writing raw bytes avoids requiring 4-byte alignment on the title's `*mut u8`.
            let out = unsafe { std::slice::from_raw_parts_mut(output, bytes) };
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
        } else {
            #[cfg(target_endian = "little")]
            // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
            // `kept` is in `pcm_scratch` so it cannot overlap `output`.
            unsafe {
                std::ptr::copy_nonoverlapping(kept.as_ptr().cast::<u8>(), output, bytes);
            }
            #[cfg(not(target_endian = "little"))]
            {
                // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
                // a byte slice needs no alignment, and `kept` cannot overlap it.
                let out = unsafe { std::slice::from_raw_parts_mut(output, bytes) };
                for (dst, &sample) in out.as_chunks_mut::<4>().0.iter_mut().zip(kept) {
                    *dst = sample.to_le_bytes();
                }
            }
        }
    }
    result.frames = frames as u32;
    result.output_length = bytes as u32;
}

pub(crate) extern "win64" fn XApuDequeueResult(
    handle: *mut Connection,
    out: *mut ApuResult,
) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let Some(shared) = connection(handle) else {
        return E_INVALIDARG;
    };
    let mut state = lock(&connection);
    // Results keep command order: only the head slot, finished, dequeues.
    let Some(front) = state.results.front() else {
        return PENDING_RESULTS;
    };
    if !front.is_done() {
        return PENDING_RESULTS;
    }
    let slot = state.results.pop_front().expect("front was just checked");
    let result = *slot.result.lock().unwrap_or_else(|e| e.into_inner());
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    put(out, result)
}

pub(crate) extern "win64" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    let Some(shared) = connection(handle) else {
        return 0;
    };
    let state = lock(&shared);
    if state.decoders.is_empty() {
        return 0;
    }
    // An optional out parameter: null is no error.
    put(total, state.dequeued);
    state.results.iter().filter(|slot| slot.is_done()).count() as u32
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};

    fn id(kind: u32, stream: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 7,
            options: 0,
            context: 0x1234,
        }
    }

    #[test]
    fn decodes_opus_as_the_title_drives_it() {
        assert_eq!(size_of::<ApuResult>(), 0x50);
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 256,
            commands_per_stream: 2,
            memory: 0x10_4000,
            frames_per_output: 0,
            options: 1 | RESULT_EVENT,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();

        let activate = Activate {
            id: id(ACTIVATE, 3),
            channels: 2,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
            S_OK
        );

        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let process = Process {
            id: CommandId {
                options: SIGNAL,
                ..id(PROCESS, 3)
            },
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 0xf00 * 2,
            output: base.wrapping_add(0x14000),
        };
        let mut total = 0;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            S_OK
        );
        assert_eq!(total, 2);
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            QUEUE_FULL
        );
        assert_eq!(
            pengvin_win32::sync::WaitForSingleObject(output.result_event, 1_000),
            pengvin_win32::sync::WAIT_OBJECT_0
        );
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 2);

        let mut result = ApuResult::default();
        assert_eq!(XApuDequeueResult(handle, &mut result), S_OK);
        let first = result;
        let (kind, error, context) = (first.id.kind, first.error, first.id.context);
        assert_eq!((kind, error, context), (ACTIVATE, S_OK, 0x1234));
        assert_eq!(XApuDequeueResult(handle, &mut result), S_OK);
        let decoded = result;
        let (kind, error, frames, length) = (
            decoded.id.kind,
            decoded.error,
            decoded.frames,
            decoded.output_length,
        );
        assert_eq!((kind, error, frames, length), (PROCESS, S_OK, 960, 960 * 8));
        // SAFETY: the decoder wrote 960 stereo frames there.
        let pcm =
            unsafe { std::slice::from_raw_parts(base.wrapping_add(0x14000).cast::<f32>(), 1920) };
        let energy: f32 = pcm.iter().map(|s| s * s).sum::<f32>() / 1920.0;
        assert!(energy > 0.01, "decoded a tone, energy {energy}");
        assert_eq!(XApuDequeueResult(handle, &mut result), PENDING_RESULTS);
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);

        let mut stray = process;
        stray.id.stream = 4;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const stray).cast(), &mut total),
            S_OK
        );
        assert_eq!(XApuDequeueResult(handle, &mut result), S_OK);
        let error = result.error;
        assert_eq!(error, INVALID_STREAM);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_into_unaligned_output_interleaved_and_deinterleaved() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| {
                let phase = (i / 2) as f32 * std::f32::consts::TAU / 48_000.0;
                if i % 2 == 0 {
                    (phase * 440.0).sin() * 0.5
                } else {
                    (phase * 880.0).sin() * 0.25
                }
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        for (options, deinterleaved) in [(0u32, false), (DEINTERLEAVED_OUTPUT, true)] {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 4,
                commands_per_stream: 4,
                memory: 0x4_0000,
                frames_per_output: 0,
                options,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
            let base = output.memory.cast::<u8>();

            for bad_channels in [0u32, 3, u32::MAX] {
                let bad = Activate {
                    id: id(ACTIVATE, 0),
                    channels: bad_channels,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const bad).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = ApuResult::default();
                assert_eq!(XApuDequeueResult(handle, &mut res), S_OK);
                let err = res.error;
                assert_eq!(err, E_INVALIDARG, "channels={bad_channels}");
            }

            for stream in [0u32, 1] {
                let activate = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = ApuResult::default();
                assert_eq!(XApuDequeueResult(handle, &mut res), S_OK);
                let err = res.error;
                assert_eq!(err, S_OK);
            }

            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            let aligned_out = base.wrapping_add(0x10000);
            let unaligned_out = base.wrapping_add(0x20001);

            for (stream, out_ptr, frame_count) in [
                (0u32, aligned_out, 960u32),
                (1u32, unaligned_out, 960u32),
                (1u32, base.wrapping_add(0x30003), 0u32),
            ] {
                let proc_cmd = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count,
                    input_length: n as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: out_ptr,
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const proc_cmd).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = ApuResult::default();
                assert_eq!(XApuDequeueResult(handle, &mut res), S_OK);
                let decoded = res;
                let (err, frames, len) = (decoded.error, decoded.frames, decoded.output_length);
                assert_eq!((err, frames, len), (S_OK, frame_count, frame_count * 8));
            }

            // SAFETY: both output regions are inside connection memory and hold 960 * 8 bytes.
            let (aligned_bytes, unaligned_bytes) = unsafe {
                (
                    std::slice::from_raw_parts(aligned_out, 960 * 8),
                    std::slice::from_raw_parts(unaligned_out, 960 * 8),
                )
            };
            assert_eq!(
                unaligned_bytes, aligned_bytes,
                "unaligned output must match aligned output (deinterleaved={deinterleaved})"
            );
            let samples: Vec<f32> = unaligned_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            let energy: f32 = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            assert!(
                energy > 0.01,
                "expected decoded tone (deinterleaved={deinterleaved}), energy={energy}"
            );
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    #[test]
    fn direct_and_scratch_paths_match_with_slicing_and_bad_packets() {
        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 4,
            commands_per_stream: 4,
            memory: 0x4_0000,
            frames_per_output: 0,
            options: 0,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();

        for stream in [0u32, 1] {
            let activate = Activate {
                id: id(ACTIVATE, stream),
                channels: 1,
                init_length: 0,
                init: std::ptr::null(),
                start_pitch: 1.0,
                processing_length: 0,
                processing: std::ptr::null_mut(),
            };
            assert_eq!(
                XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
                S_OK
            );
            let mut res = ApuResult::default();
            assert_eq!(XApuDequeueResult(handle, &mut res), S_OK);
        }

        // SAFETY: inside connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };

        let full_out = base.wrapping_add(0x10000);
        let cmd0 = Process {
            id: id(PROCESS, 0),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 960 * 4,
            output: full_out,
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const cmd0).cast(), std::ptr::null_mut()),
            S_OK
        );
        let mut res = ApuResult::default();
        assert_eq!(XApuDequeueResult(handle, &mut res), S_OK);
        let r0 = res;
        assert_eq!(
            (r0.error, r0.frames, r0.output_length),
            (S_OK, 960, 960 * 4)
        );

        let slice_out = base.wrapping_add(0x20000);
        let cmd1 = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 120,
            frame_count: 300,
            input_length: n as u32,
            input: base,
            output_length: 300 * 4,
            output: slice_out,
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const cmd1).cast(), std::ptr::null_mut()),
            S_OK
        );
        assert_eq!(XApuDequeueResult(handle, &mut res), S_OK);
        let r1 = res;
        assert_eq!(
            (r1.error, r1.frames, r1.output_length),
            (S_OK, 300, 300 * 4)
        );

        // SAFETY: inside connection memory.
        let (full_bytes, slice_bytes) = unsafe {
            (
                std::slice::from_raw_parts(full_out, 960 * 4),
                std::slice::from_raw_parts(slice_out, 300 * 4),
            )
        };
        assert_eq!(slice_bytes, &full_bytes[120 * 4..420 * 4]);

        let bad_in = base.wrapping_add(0x30000);
        // SAFETY: inside connection memory.
        unsafe {
            bad_in.write(0x03);
            bad_in.add(1).write(0x00);
        }
        let bad_cmd = Process {
            id: id(PROCESS, 0),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: 2,
            input: bad_in,
            output_length: 960 * 4,
            output: full_out,
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const bad_cmd).cast(), std::ptr::null_mut()),
            S_OK
        );
        assert_eq!(XApuDequeueResult(handle, &mut res), S_OK);
        let r_bad = res;
        assert_eq!(
            (r_bad.error, r_bad.frames, r_bad.output_length),
            (BAD_PACKET, 0, 0)
        );

        assert_eq!(XApuDisconnect(handle), S_OK);
    }
}
