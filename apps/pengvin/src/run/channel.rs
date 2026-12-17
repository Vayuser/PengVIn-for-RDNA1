use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use pengvin_core::bench_stats::{self, FrameSample, Present, SegmentBoundary, ShaderObjectCache};
use pengvin_gpu::frame::{
    PresentSample, PresentSamples, begin_present_drain, drain_present_samples, latest_present_id,
    start_present_sampling, stop_present_sampling, try_stop_present_sampling,
};
use pengvin_loader::script_hook::{
    BenchmarkExportAck, BenchmarkFlightEvent, BenchmarkFlightHooks, BenchmarkOrigin, BenchmarkResults,
    BenchmarkRunOutcome, BenchmarkSegment, BenchmarkSessionEvent, BenchmarkSessionHooks, BenchmarkStart,
    install_benchmark_flight_hooks, install_benchmark_present_id_reader,
    install_benchmark_session_hooks, restore_after_benchmark, show_benchmark_results,
    update_benchmark_results_export,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::session::ResultsPresentation;
use crate::benchmark::{
    Event, EventKind, FocusLoss, Gtt, HudSamplerSpan, MonotonicNs, RouteHash, RunOutcome, Segment,
    measured_hud_levels,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub compiled: u64,
    pub cached: u64,
    pub failed: u64,
    pub seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub enum Message {
    Performance { batch: Box<pengvin_gpu::light::Batch> },
    BenchmarkPrepare { request: u64 },
    BenchmarkRun {
        run_id: String,
        payload: Box<Message>,
    },
    BenchmarkStarted {
        epoch: u64,
        hash: Option<RouteHash>,
        launch: bool,
        shader_object_cache: Option<ShaderObjectCache>,
    },
    BenchmarkCacheOpened { cache: ShaderObjectCache },
    BenchmarkStartupTimedOut,
    /// The title lost a run before its flush was written: the host ends that attempt with what it has.
    BenchmarkAbandoned,
    /// Sent at a run's start: whether the display or pacing the PengVIn page applied differs from boot.
    BenchmarkDisplayChanged { changed: bool },
    BenchmarkMenu { graphics: crate::benchmark::provenance::MenuGraphics },
    Started,
    Progress(Progress),
    Checkpoint,
    Finished,
    Failed { why: String },
    DeviceLost { why: String },
    RouteDone,
    RouteLost { why: String },
    BenchmarkRoute {
        hash: RouteHash,
    },
    BenchmarkTitle {
        build_id: String,
    },
    BenchmarkGpu {
        vendor: u32,
        device: u32,
        name: String,
    },
    BenchmarkDisplay {
        output: [u32; 2],
        render: [u32; 2],
        upscaler: String,
        frame_generation: bool,
    },
    BenchmarkFrameGeneration {
        active: bool,
    },
    BenchmarkEvent {
        event: Event,
    },
    BenchmarkMemory {
        event: Event,
        psi: Option<f64>,
        vram: Option<f64>,
        gtt: Option<Gtt>,
    },
    BenchmarkFlush {
        seq: u64,
        at_ns: MonotonicNs,
        lost_events: u64,
        no_present_progress: bool,
    },
}

pub struct Channel(Mutex<File>);

impl Channel {
    pub fn adopt(fd: RawFd) -> Self {
        Self(Mutex::new(File::from(unsafe { OwnedFd::from_raw_fd(fd) })))
    }

    pub fn send(&self, message: &Message) {
        let _ = self.write(message);
    }

    pub fn write(&self, message: &Message) -> std::io::Result<()> {
        self.deliver(message).1
    }

    /// Writes one message line and says how much of it reached the channel.
    pub(crate) fn deliver(&self, message: &Message) -> (Delivery, std::io::Result<()>) {
        let mut line = match serde_json::to_string(message) {
            Ok(line) => line,
            Err(error) => return (Delivery::Nothing, Err(error.into())),
        };
        line.push('\n');
        let mut file = self.0.lock().unwrap_or_else(|p| p.into_inner());
        write_line(&mut *file, line.as_bytes())
    }
}

/// How much of one message line reached the channel: a partial line breaks the framing after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Delivery {
    #[default]
    Nothing,
    Whole,
    Partial,
}

fn write_line(out: &mut impl Write, line: &[u8]) -> (Delivery, std::io::Result<()>) {
    let mut written = 0;
    let failed = |written: usize, error| (if written == 0 { Delivery::Nothing } else { Delivery::Partial }, Err(error));
    while written < line.len() {
        match out.write(&line[written..]) {
            Ok(0) => return failed(written, io::ErrorKind::WriteZero.into()),
            Ok(count) => written += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return failed(written, error),
        }
    }
    (Delivery::Whole, Ok(()))
}

pub fn listen(from: impl Read, mut heard: impl FnMut(Message, u64)) -> u64 {
    let mut lost = 0;
    for line in BufReader::new(from).lines() {
        let Ok(line) = line else {
            return lost + 1;
        };
        match serde_json::from_str(&line) {
            Ok(message) => heard(message, lost),
            Err(_) => lost += 1,
        }
    }
    lost
}

pub fn handoff<T: DeserializeOwned>(fd: RawFd) -> Result<T, String> {
    let mut text = String::new();
    let mut file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    file.rewind()
        .and_then(|()| file.read_to_string(&mut text))
        .map_err(|error| format!("reading what the run handed over: {error}"))?;
    serde_json::from_str(&text).map_err(|error| format!("what the run handed over: {error}"))
}

const ACK_TIMEOUT: Duration = Duration::from_secs(30);

static SINK: OnceLock<BenchmarkSink> = OnceLock::new();
static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);

struct BenchmarkSink {
    channel: &'static Channel,
    ack: Mutex<BufReader<UnixStream>>,
    origin_ns: u64,
    silent: bool,
    interactive: bool,
    preparations: AtomicU64,
    prepared: AtomicBool,
    pump_started: Once,
    /// Whether the threads that send every run message and finish every interactive run are running.
    pump_alive: AtomicBool,
    /// A run was lost before its flush and the host did not confirm its end, so it refuses new runs.
    stranded: AtomicBool,
    /// Run messages the pump could not write; the run's flush counts them, after the pump's last write.
    sent_lost: AtomicU64,
    wake: Condvar,
    finish_wake: Condvar,
    /// Taken under `state` and held while writing without it, so a flush never overtakes samples.
    /// Lock order: `writing` before `ack`, and a terminal message releases it before awaiting its reply.
    writing: Mutex<()>,
    state: Mutex<SinkState>,
}

#[derive(Default)]
struct SinkState {
    next_route: Option<RouteHash>,
    fidelityfx: Option<([u32; 2], [u32; 2], String)>,
    run: Option<Producer>,
    /// Ended interactive runs the finisher still has to flush, oldest first.
    finishing: VecDeque<FinishJob>,
}

struct Producer {
    id: String,
    origin: BenchmarkOrigin,
    lost: u64,
    presents: Vec<PresentSample>,
    hud_samples: Vec<pengvin_gpu::frame::HudSample>,
    hud_sampler_incomplete: bool,
    boundaries: Vec<SegmentBoundary>,
    focus_losses: Vec<FocusLoss>,
    measured: bool,
    upscaling: Option<(pengvin_gpu::upscaler::Dispatch, u64)>,
    next_memory: Instant,
    sampling: bool,
    /// Whether frame generation served the title when sampling stopped: it may resume after.
    generated: Option<bool>,
    no_present_progress: bool,
    /// The run's messages in order, not sent yet: only the pump and the run's flush send them.
    unsent: Vec<Message>,
}

pub(crate) fn install_benchmark(
    origin_ns: u64,
    ack_fd: RawFd,
    presentation: ResultsPresentation,
    interactive: bool,
    channel: &'static Channel,
) -> anyhow::Result<()> {
    let ack = UnixStream::from(unsafe { OwnedFd::from_raw_fd(ack_fd) });
    if unsafe { libc::fcntl(ack_fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let silent = presentation == ResultsPresentation::Silent;
    pengvin_loader::script_hook::set_benchmark_results_silent(silent);
    SINK.set(BenchmarkSink {
        channel,
        ack: Mutex::new(BufReader::new(ack)),
        origin_ns,
        silent,
        interactive,
        preparations: AtomicU64::new(0),
        prepared: AtomicBool::new(!interactive),
        pump_started: Once::new(),
        pump_alive: AtomicBool::new(false),
        stranded: AtomicBool::new(false),
        sent_lost: AtomicU64::new(0),
        wake: Condvar::new(),
        finish_wake: Condvar::new(),
        writing: Mutex::new(()),
        state: Mutex::default(),
    })
    .ok()
    .ok_or_else(|| anyhow::anyhow!("benchmark child sink already installed"))?;
    install_benchmark_flight_hooks(BenchmarkFlightHooks {
        origin_ns,
        route_hash,
        event: |_, _| {},
        accepted_presents,
        flush: || {},
    })
    .ok()
    .ok_or_else(|| anyhow::anyhow!("benchmark flight hooks already installed"))?;
    if !interactive {
        pengvin_gpu::d3d12x::on_shader_object_cache_opened(report_shader_object_cache_opened);
    }
    install_benchmark_session_hooks(BenchmarkSessionHooks {
        prepare: prepare_benchmark,
        observe_shader_object_cache: pengvin_gpu::d3d12x::shader_object_cache,
        start_present_sampling: start_run,
        stop_present_sampling: finish_run,
        event: session_event,
    })
    .ok()
    .ok_or_else(|| anyhow::anyhow!("benchmark session hooks already installed"))?;
    install_benchmark_present_id_reader(latest_present_id)
        .ok()
        .ok_or_else(|| anyhow::anyhow!("benchmark present reader already installed"))?;
    pengvin_gpu::vk::on_physical_device_selected(report_physical_device);
    Ok(())
}

fn report_physical_device(vendor: u32, device: u32, name: &str) {
    let Some(sink) = SINK.get() else {
        return;
    };
    sink.channel.send(&Message::BenchmarkGpu {
        vendor,
        device,
        name: name.to_owned(),
    });
}

pub(crate) fn benchmark_title_loaded(info: &pengvin_pe::ImageInfo) -> anyhow::Result<()> {
    let Some(sink) = SINK.get() else {
        return Ok(());
    };
    let codeview = info.codeview.as_ref().map_or_else(
        || "no-codeview".to_owned(),
        pengvin_pe::CodeViewInfo::symbol_key,
    );
    let build_id = format!(
        "pe-{:08x}-{:08x}-{codeview}",
        info.timestamp, info.size_of_image
    );
    if let Err(error) = sink.channel.write(&Message::BenchmarkTitle { build_id }) {
        if !sink.interactive {
            return Err(error.into());
        }
        tracing::warn!(%error, "could not report the title build to the benchmark host");
    }
    Ok(())
}

fn report_shader_object_cache_opened(cache: ShaderObjectCache) {
    sink().channel.send(&Message::BenchmarkCacheOpened { cache });
}

/// Reports the display values the title ended up running with, after its own FSR and
/// aspect-ratio patches decided what the requested settings actually mean.
pub(crate) fn benchmark_display(
    output: [u32; 2],
    render: [u32; 2],
    upscaler: String,
    frame_generation: bool,
) {
    let Some(sink) = SINK.get() else {
        return;
    };
    let upscaler = if let Some((_, quality)) = upscaler.split_once(':') {
        sink.state().fidelityfx = Some((output, render, quality.to_owned()));
        String::new()
    } else {
        upscaler
    };
    sink.channel.send(&Message::BenchmarkDisplay {
        output,
        render,
        upscaler,
        frame_generation,
    });
}

/// Reports whether the title's frame generation is served at runtime: the swapchain can give it up
/// after boot decided the display report's estimate, so the last value before the flush covers the
/// run.
pub(crate) fn benchmark_frame_generation(active: bool) {
    let Some(sink) = SINK.get() else {
        return;
    };
    sink.channel.send(&Message::BenchmarkFrameGeneration { active });
}

pub(crate) fn play_frame_generation(active: bool) {
    if SINK.get().is_some_and(|sink| sink.interactive && !sink.pump_started.is_completed()) {
        benchmark_frame_generation(active);
    }
}

fn prepare_benchmark() -> Result<(), String> {
    prepare_on(sink())
}

fn prepare_on(sink: &'static BenchmarkSink) -> Result<(), String> {
    if sink.stranded.load(Ordering::Acquire) {
        return Err("an earlier benchmark run could not be ended with the host; restart the title to benchmark".into());
    }
    // Every shown run (a card) is finished by the pump; only a silent run flushes inline.
    if !sink.silent && !sink.pump_alive() {
        return Err("the benchmark evidence worker could not start; restart the title to benchmark".into());
    }
    if sink.prepared.load(Ordering::Acquire) {
        return Ok(());
    }
    let request = sink.preparations.fetch_add(1, Ordering::Relaxed);
    match sink.acknowledgement(&format!("prepare-{request}"), || {
        sink.channel.write(&Message::BenchmarkPrepare { request })
    }) {
        Ok(reply) if reply == "ready" => {
            sink.prepared.store(true, Ordering::Release);
            Ok(())
        }
        Ok(_) => Err("benchmark host could not prepare the session; see the run log".into()),
        Err(error) => Err(format!("benchmark preparation was not confirmed: {error}")),
    }
}

fn sink() -> &'static BenchmarkSink {
    SINK.get()
        .expect("benchmark flight hooks require an installed sink")
}

fn next_seq() -> u64 {
    NEXT_SEQ.fetch_add(1, Ordering::Relaxed)
}

/// An outbox entry as the channel carries it: the session-wide frame generation sample goes unwrapped.
fn outbound(run_id: &str, message: Message) -> Message {
    match message {
        Message::BenchmarkFrameGeneration { .. } | Message::BenchmarkDisplay { .. } => message,
        payload => Message::BenchmarkRun { run_id: run_id.into(), payload: Box::new(payload) },
    }
}

/// Takes a batch into the run; its present events wait in the outbox.
fn absorb(run: &mut Producer, batch: Option<PresentSamples>) {
    let Some(batch) = batch else { return };
    run.lost += batch.newly_lost_events;
    run.hud_samples.extend(batch.hud_samples);
    run.hud_sampler_incomplete |= batch.hud_sampler_incomplete;
    for sample in batch.samples {
        run.presents.push(sample);
        run.unsent.push(Message::BenchmarkEvent { event: sample.into() });
    }
}

impl Producer {
    fn new(id: &str, origin: BenchmarkOrigin, sampling: bool) -> Self {
        Self {
            id: id.into(),
            origin,
            sampling,
            generated: None,
            lost: u64::from(!sampling),
            presents: Vec::new(),
            hud_samples: Vec::new(),
            hud_sampler_incomplete: !sampling,
            boundaries: Vec::new(),
            focus_losses: Vec::new(),
            measured: false,
            upscaling: None,
            next_memory: Instant::now(),
            no_present_progress: false,
            unsent: Vec::new(),
        }
    }
}

impl BenchmarkSink {
    fn state(&self) -> std::sync::MutexGuard<'_, SinkState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn elapsed(&self) -> MonotonicNs {
        MonotonicNs(crate::benchmark::cli::now_ns().saturating_sub(self.origin_ns))
    }

    fn write(&self, run: &mut Producer, payload: Message) -> std::io::Result<()> {
        self.channel
            .write(&Message::BenchmarkRun {
                run_id: run.id.clone(),
                payload: Box::new(payload),
            })
            .inspect_err(|_| run.lost += 1)
    }

    fn event(&self, run: &mut Producer, at_ns: MonotonicNs, kind: EventKind) {
        let _ = self.write(
            run,
            Message::BenchmarkEvent {
                event: Event {
                    seq: next_seq(),
                    at_ns,
                    kind,
                },
            },
        );
    }

    fn presents(&self, run: &mut Producer, batch: Option<PresentSamples>) {
        absorb(run, batch);
        for message in std::mem::take(&mut run.unsent) {
            if self.channel.write(&outbound(&run.id, message)).is_err() {
                run.lost += 1;
            }
        }
    }

    /// The write turn, waiting for it after `contended` when another writer holds it.
    fn write_turn(&self, contended: impl FnOnce()) -> std::sync::MutexGuard<'_, ()> {
        self.try_writing().unwrap_or_else(|| {
            contended();
            self.writing.lock().unwrap_or_else(|error| error.into_inner())
        })
    }

    /// The write turn, unless the finish worker is flushing an earlier run; then the pump waits a tick.
    fn try_writing(&self) -> Option<std::sync::MutexGuard<'_, ()>> {
        match self.writing.try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(error)) => Some(error.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// The write turn for a flush, after the pump's batch; `contended` runs before it waits for the pump.
    fn flush_writes(
        &self,
        run: &mut Producer,
        samples: Option<PresentSamples>,
        contended: impl FnOnce(),
    ) -> std::sync::MutexGuard<'_, ()> {
        let writing = self.write_turn(contended);
        run.lost += self.sent_lost.swap(0, Ordering::Relaxed);
        self.presents(run, samples);
        writing
    }

    /// Writes one run's messages without `state`, so the script thread never waits on the channel.
    fn send_unlocked(&self, writing: std::sync::MutexGuard<'_, ()>, run_id: &str, messages: Vec<Message>) {
        let sent = messages.into_iter().map(|message| self.channel.write(&outbound(run_id, message)));
        let lost = sent.filter(Result::is_err).count() as u64;
        self.sent_lost.fetch_add(lost, Ordering::Relaxed);
        drop(writing);
    }

    /// Starts the pump and the finisher once; false when either could not start, or one stopped.
    fn pump_alive(&'static self) -> bool {
        self.pump_started.call_once(|| {
            // Alive before either starts, so a worker that stops at once is not marked alive after.
            self.pump_alive.store(true, Ordering::Release);
            let spawn = |name: &'static str, work: fn(&'static Self)| {
                std::thread::Builder::new().name(name.into()).spawn(move || {
                    let _ = catch_unwind(AssertUnwindSafe(|| work(self)));
                    self.worker_stopped(name);
                })
            };
            if let Err(error) = spawn(EVIDENCE_WORKER, Self::pump).and_then(|_| spawn(FINISH_WORKER, Self::finisher)) {
                self.pump_alive.store(false, Ordering::Release);
                tracing::error!(%error, "could not start the benchmark evidence worker");
            }
        });
        self.pump_alive.load(Ordering::Acquire)
    }

    fn finisher(&'static self) {
        let mut state = self.state();
        loop {
            let Some(job) = state.finishing.pop_front() else {
                state = self.finish_wake.wait(state).unwrap_or_else(|error| error.into_inner());
                continue;
            };
            drop(state);
            flush_shown(job, CARD, flush_run);
            finished_one();
            state = self.state();
        }
    }

    fn pump(&'static self) {
        let mut state = self.state();
        loop {
            let Some(run) = state.run.as_mut() else {
                state = self
                    .wake
                    .wait(state)
                    .unwrap_or_else(|error| error.into_inner());
                continue;
            };
            if run.sampling {
                absorb(run, drain_present_samples(&run.id));
                let batch = stop_sampling(run, pengvin_gpu::frame_generation_running, |id| {
                    try_stop_present_sampling(id, false)
                });
                absorb(run, batch);
            }
            if !run.unsent.is_empty()
                && let Some(writing) = self.try_writing()
            {
                let messages = std::mem::take(&mut run.unsent);
                let id = run.id.clone();
                drop(state);
                self.send_unlocked(writing, &id, messages);
                state = self.state();
            }
            let Some(run) = state.run.as_mut() else { continue };
            if run.measured && Instant::now() >= run.next_memory {
                let id = run.id.clone();
                drop(state);
                let sample = Memory::read();
                state = self.state();
                if let Some(run) = state
                    .run
                    .as_mut()
                    .filter(|run| run.id == id && run.measured)
                    && let Some(writing) = self.try_writing()
                {
                    run.next_memory = Instant::now() + Duration::from_secs(1);
                    let message = Message::BenchmarkMemory {
                        event: Event {
                            seq: next_seq(),
                            at_ns: self.elapsed(),
                            kind: EventKind::Resources {
                                ram_bytes: sample.ram,
                                vram_bytes: sample.process_vram,
                            },
                        },
                        psi: sample.psi,
                        vram: sample.vram,
                        gtt: sample.gtt,
                    };
                    drop(state);
                    self.send_unlocked(writing, &id, vec![message]);
                    state = self.state();
                }
            }
            (state, _) = self
                .wake
                .wait_timeout(state, Duration::from_millis(100))
                .unwrap_or_else(|error| error.into_inner());
        }
    }
}

fn route_hash(hash: String) {
    sink().state().next_route = Some(RouteHash(hash));
}

fn benchmark_hud_now() -> u64 {
    sink().elapsed().0
}

fn start_run(start: &BenchmarkStart<'_>) {
    let BenchmarkStart { run_id, epoch, origin, launch, shader_object_cache } = *start;
    let sink = sink();
    sink.pump_alive();
    let mut state = sink.state();
    if state.run.is_some() {
        return;
    }
    NEXT_SEQ.store(1, Ordering::Relaxed);
    pengvin_core::hud::start_flight(benchmark_hud_now);
    let sampling = start_present_sampling(run_id, epoch, sink.origin_ns, next_seq);
    let mut run = Producer::new(run_id, origin, sampling);
    let hash = state.next_route.take();
    run.unsent.push(Message::BenchmarkStarted {
        epoch,
        hash,
        launch,
        shader_object_cache: shader_object_cache.cloned(),
    });
    let changed = display_changed(
        pengvin_win32::window::fullscreen_changed(),
        crate::pengvin_menu::enabled(),
        crate::pengvin_menu::config::display_changed,
    );
    run.unsent.push(Message::BenchmarkDisplayChanged { changed });
    run.unsent.push(Message::BenchmarkMenu { graphics: crate::benchmark::provenance::MenuGraphics::current() });
    // Sent with the outbox, so the script thread does not write the channel at the run's start.
    run.unsent.push(Message::BenchmarkFrameGeneration { active: pengvin_gpu::frame_generation_running() });
    state.run = Some(run);
    sink.wake.notify_one();
}

/// Alt+Enter changes the window with the page off too; the page's own picks count only with it on.
fn display_changed(window_changed: bool, page_on: bool, page_changed: impl FnOnce() -> bool) -> bool {
    window_changed || (page_on && page_changed())
}

fn session_event(run_id: &str, at_ns: u64, event: BenchmarkSessionEvent) {
    let sink = sink();
    let mut state = sink.state();
    let SinkState { run, fidelityfx, .. } = &mut *state;
    let Some(run) = run.as_mut().filter(|run| run.id == run_id) else {
        return;
    };
    if matches!(event, BenchmarkSessionEvent::MeasureOpened | BenchmarkSessionEvent::MeasureClosed)
        && let Some((output, render, quality)) = fidelityfx
    {
        use pengvin_gpu::upscaler::Provider;
        let active = pengvin_gpu::upscaler::dispatch();
        let dispatches = pengvin_gpu::external::upscaler_dispatches();
        if matches!(event, BenchmarkSessionEvent::MeasureOpened) {
            run.upscaling = Some((active, dispatches));
        }
        let confirmed = run.upscaling.is_some_and(|(provider, start)| provider == active && dispatches > start);
        let upscaler = match active.provider() {
            _ if !confirmed => String::new(),
            Provider::Fsr3 => format!("fsr3:{quality}"),
            Provider::Fsr4 => format!("fsr4:{quality}"),
            Provider::Dlss => format!("dlss_m:{quality}"),
            Provider::Xess => format!("xess:{quality}"),
            Provider::Unknown => String::new(),
        };
        run.unsent.push(Message::BenchmarkDisplay {
            output: *output,
            render: *render,
            upscaler,
            frame_generation: pengvin_gpu::frame_generation_running(),
        });
    }
    if take_session_event(run, at_ns, event) {
        sink.wake.notify_one();
    }
}

/// Records a script-thread event on the run without writing the channel; true when the pump has work.
fn take_session_event(run: &mut Producer, at_ns: u64, event: BenchmarkSessionEvent) -> bool {
    match event {
        BenchmarkSessionEvent::RunStarted => false,
        BenchmarkSessionEvent::MeasureOpened => {
            run.measured = true;
            true
        }
        BenchmarkSessionEvent::MeasureClosed => {
            run.measured = false;
            if run.sampling {
                begin_present_drain(&run.id);
            }
            run.sampling
        }
        // finish_run stops sampling and the worker sends the last batch.
        BenchmarkSessionEvent::FlightFinished => false,
        BenchmarkSessionEvent::FocusLost { start_ns } => {
            run.focus_losses.push(FocusLoss { start_ns: MonotonicNs(start_ns), end_ns: MonotonicNs(at_ns) });
            false
        }
        BenchmarkSessionEvent::StartupTimedOut => {
            run.unsent.push(Message::BenchmarkStartupTimedOut);
            true
        }
        BenchmarkSessionEvent::Flight(event) => {
            if let Some((segment, started)) = match event {
                BenchmarkFlightEvent::SegmentStarted { segment } => Some((segment, true)),
                BenchmarkFlightEvent::SegmentEnded { segment } => Some((segment, false)),
                _ => None,
            } {
                run.boundaries.push(SegmentBoundary {
                    segment: match segment {
                        BenchmarkSegment::Warmup => bench_stats::Segment::Warmup,
                        BenchmarkSegment::Measured => bench_stats::Segment::Measured,
                        BenchmarkSegment::Cooldown => bench_stats::Segment::Cooldown,
                    },
                    at_ns,
                    started,
                });
            }
            let kind = match event {
                BenchmarkFlightEvent::SegmentStarted { segment } => EventKind::SegmentStarted {
                    segment: segment_of(segment),
                },
                BenchmarkFlightEvent::SegmentEnded { segment } => EventKind::SegmentEnded {
                    segment: segment_of(segment),
                },
                BenchmarkFlightEvent::CameraRetaken => EventKind::CameraRetaken,
                BenchmarkFlightEvent::RouteAborted => EventKind::RouteAborted,
                BenchmarkFlightEvent::RunEnded { outcome } => {
                    run.no_present_progress =
                        matches!(outcome, BenchmarkRunOutcome::NoPresentProgress { .. });
                    let outcome = match outcome {
                        BenchmarkRunOutcome::Completed
                        | BenchmarkRunOutcome::NoPresentProgress { .. } => RunOutcome::Completed,
                        BenchmarkRunOutcome::Interrupted => RunOutcome::Interrupted,
                    };
                    EventKind::RunEnded { outcome }
                }
            };
            // The script thread never writes the channel: the pump or the run's flush sends it in order.
            run.unsent.push(Message::BenchmarkEvent { event: Event { seq: next_seq(), at_ns: MonotonicNs(at_ns), kind } });
            true
        }
    }
}

/// Stops the run's sampling through `stop`, reading frame generation first: it resumes once sampling stops.
fn stop_sampling(
    run: &mut Producer,
    generation: impl FnOnce() -> bool,
    stop: impl FnOnce(&str) -> Option<PresentSamples>,
) -> Option<PresentSamples> {
    if !run.sampling {
        return None;
    }
    let generated = generation();
    let batch = stop(&run.id)?;
    run.sampling = false;
    run.generated = Some(generated);
    Some(batch)
}

/// The run's last samples and whether frame generation served it, as read when sampling stopped.
fn finish_sampling(
    run: &mut Producer,
    generation: impl Fn() -> bool,
    stop: impl FnOnce(&str) -> Option<PresentSamples>,
) -> (Option<PresentSamples>, bool) {
    let samples = stop_sampling(run, &generation, stop);
    // Sampling that never started never held frame generation back.
    (samples, run.generated.unwrap_or_else(generation))
}

fn segment_of(segment: BenchmarkSegment) -> Segment {
    match segment {
        BenchmarkSegment::Warmup => Segment::Warmup,
        BenchmarkSegment::Measured => Segment::Measured,
        BenchmarkSegment::Cooldown => Segment::Cooldown,
    }
}

fn accepted_presents(start_ns: u64, end_ns: u64) -> u64 {
    let sink = sink();
    let mut state = sink.state();
    let Some(run) = &mut state.run else { return 0 };
    absorb(run, drain_present_samples(&run.id));
    run.presents
        .iter()
        .filter(|sample| {
            sample.outcome == pengvin_gpu::frame::PresentOutcome::Accepted
                && (start_ns..end_ns).contains(&sample.at_ns)
        })
        .count() as u64
}

fn show_results_unless_silent(
    silent: bool,
    results: pengvin_loader::script_hook::BenchmarkResults,
    show: impl FnOnce(pengvin_loader::script_hook::BenchmarkResults),
) {
    if !silent {
        show(results);
    }
}

fn frozen_results(
    run_id: &str,
    origin: BenchmarkOrigin,
    presents: &mut [PresentSample],
    boundaries: &[SegmentBoundary],
    hud_changes: Vec<(u64, pengvin_core::hud::Level)>,
) -> BenchmarkResults {
    presents.sort_unstable_by_key(|sample| sample.seq);
    let windows: Vec<_> = [
        bench_stats::Segment::Warmup,
        bench_stats::Segment::Measured,
        bench_stats::Segment::Cooldown,
    ]
    .into_iter()
    .filter_map(|segment| bench_stats::segment_window(boundaries.iter().copied(), segment))
    .collect();
    let mut samples = Vec::new();
    for &window in &windows {
        let presents = presents.iter().map(|sample| {
            (
                Present {
                    id: sample.present_id,
                    at_ns: sample.at_ns,
                    accepted: sample.outcome == pengvin_gpu::frame::PresentOutcome::Accepted,
                },
                sample,
            )
        });
        samples.extend(
            bench_stats::frame_intervals(presents, window).map(|(interval, sample)| FrameSample {
                at_ns: interval.at_ns,
                frame_ns: interval.frame_ns,
                cpu_busy_ns: sample.timing.cpu_busy_ns,
                gpu_busy_ns: sample.timing.gpu_busy_ns,
                segment: window.segment,
                compiles: Some(sample.urgent_compiles),
                links: Some(sample.urgent_links),
                hold_ns: Some(sample.hold_ns),
            }),
        );
    }
    BenchmarkResults {
        run_id: run_id.into(),
        origin,
        samples,
        windows,
        hud_changes,
    }
}

fn read_ack(ack: &mut BufReader<UnixStream>, key: &str, timeout: Duration) -> io::Result<String> {
    let deadline = Instant::now() + timeout;
    let mut line = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        ack.get_ref().set_read_timeout(Some(remaining))?;
        let bytes = ack.fill_buf()?;
        if bytes.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let newline = bytes.iter().position(|&byte| byte == b'\n');
        let count = newline.map_or(bytes.len(), |index| index + 1);
        if line.len() + count > 64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        line.extend_from_slice(&bytes[..count]);
        ack.consume(count);
        if newline.is_some() {
            let text = std::str::from_utf8(&line[..line.len() - 1])
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            if let Some((id, status)) = text.split_once(' ')
                && id == key
            {
                return Ok(status.to_owned());
            }
            line.clear();
        }
    }
}

impl BenchmarkSink {
    fn acknowledgement(&self, key: &str, send: impl FnOnce() -> io::Result<()>) -> io::Result<String> {
        let mut ack = self.ack.lock().unwrap_or_else(|error| error.into_inner());
        send()?;
        read_ack(&mut ack, key, ACK_TIMEOUT)
    }
}

fn finish_run(run_id: &str) {
    let sink = sink();
    let silent = sink.silent;
    let mut state = sink.state();
    if !state.run.as_ref().is_some_and(|run| run.id == run_id) {
        return;
    }
    let mut run = state.run.take().expect("matching benchmark run");
    let (samples, generated) = finish_sampling(&mut run, pengvin_gpu::frame_generation_running, stop_present_sampling);
    let hud_changes = pengvin_core::hud::flight_changes();
    pengvin_core::hud::finish_flight();
    let job = FinishJob { run, silent, samples, hud_changes, generated };
    // A silent run ends the title right after, so it flushes before that; the card waits for nobody.
    if silent {
        drop(state);
        return flush_run(job, &FlushProgress::default());
    }
    if sink.pump_alive() {
        *FINISHING.lock().unwrap_or_else(|error| error.into_inner()) += 1;
        state.finishing.push_back(job);
        sink.finish_wake.notify_one();
        return;
    }
    // No worker: preparation refuses every later in-game run, and this one flushes here.
    drop(state);
    tracing::error!(run_id, "the benchmark evidence worker is not running; flushing the run here");
    flush_shown(job, CARD, flush_run);
}

const EVIDENCE_WORKER: &str = "benchmark-evidence";
const FINISH_WORKER: &str = "benchmark-finish";

impl BenchmarkSink {
    /// After a worker unwound, never during: later runs flush on their own, and the finisher's queue gets cards.
    fn worker_stopped(&self, worker: &str) {
        let queued = {
            let mut state = self.state();
            self.pump_alive.store(false, Ordering::Release);
            if worker == FINISH_WORKER { std::mem::take(&mut state.finishing) } else { VecDeque::new() }
        };
        tracing::error!(worker, "a benchmark worker stopped; later runs flush on their own");
        for job in queued {
            recover(CARD, &job.run.id, job.run.origin, &FlushProgress::default());
            finished_one();
        }
    }
}

/// Where a shown run's card goes, and how the host's attempt for it ends.
#[derive(Clone, Copy)]
struct Card {
    show: fn(BenchmarkResults),
    update: fn(&str, BenchmarkExportAck),
    leave: fn() -> Result<(), String>,
    end_lost: fn(&str, Delivery) -> BenchmarkExportAck,
}

const CARD: Card = Card {
    show: show_benchmark_results,
    update: update_benchmark_results_export,
    leave: restore_after_benchmark,
    end_lost: end_lost_run,
};

/// How far a run's flush got: whether its card is up and how much of its flush reached the host.
#[derive(Default)]
struct FlushProgress {
    shown: Cell<bool>,
    flush: Cell<Delivery>,
}

/// Flushes a shown run; a panic is recovered after unwinding, so the flight always gets a card or leaves.
fn flush_shown(job: FinishJob, card: Card, flush: impl FnOnce(FinishJob, &FlushProgress)) {
    let (run_id, origin) = (job.run.id.clone(), job.run.origin);
    let progress = FlushProgress::default();
    if catch_unwind(AssertUnwindSafe(|| flush(job, &progress))).is_ok() {
        return;
    }
    tracing::error!(%run_id, "the benchmark export panicked");
    recover(card, &run_id, origin, &progress);
}

/// Ends the host's attempt when it did not get the whole flush, then a card that says how the export
/// ended, or, when none can be shown, the flight left.
fn recover(card: Card, run_id: &str, origin: BenchmarkOrigin, progress: &FlushProgress) {
    let export = match progress.flush.get() {
        Delivery::Whole => BenchmarkExportAck::Failed,
        delivery => catch_unwind(AssertUnwindSafe(|| (card.end_lost)(run_id, delivery)))
            .unwrap_or(BenchmarkExportAck::Failed),
    };
    let empty = || BenchmarkResults {
        run_id: run_id.into(),
        origin,
        samples: Vec::new(),
        windows: Vec::new(),
        hud_changes: Vec::new(),
    };
    if !progress.shown.get() && catch_unwind(AssertUnwindSafe(|| (card.show)(empty()))).is_err() {
        if let Err(why) = (card.leave)() {
            tracing::error!(%run_id, %why, "no benchmark card, and the flight could not be left");
        }
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| (card.update)(run_id, export))).is_err() {
        tracing::error!(%run_id, "the benchmark export's end could not be shown");
    }
}

fn end_lost_run(run_id: &str, delivery: Delivery) -> BenchmarkExportAck {
    end_lost(sink(), run_id, delivery)
}

/// Ends a run whose flush did not reach the host whole: a partial line broke the channel's framing,
/// so only an unwritten one can still be abandoned.
fn end_lost(sink: &BenchmarkSink, run_id: &str, delivery: Delivery) -> BenchmarkExportAck {
    match delivery {
        Delivery::Whole => BenchmarkExportAck::Failed,
        Delivery::Nothing => abandon_on(sink, run_id, || {}),
        Delivery::Partial => {
            strand(sink, run_id, "a partial flush broke the channel");
            BenchmarkExportAck::Failed
        }
    }
}

/// Asks the host to end a run lost before its flush; without its answer, later runs are refused.
fn abandon_on(sink: &BenchmarkSink, run_id: &str, contended: impl FnOnce()) -> BenchmarkExportAck {
    let writing = sink.write_turn(contended);
    let send = move || {
        let (_, sent) = sink.channel.deliver(&outbound(run_id, Message::BenchmarkAbandoned));
        drop(writing);
        sent
    };
    match sink.acknowledgement(run_id, send).as_deref() {
        Ok("saved") => BenchmarkExportAck::Saved,
        Ok("failed") => BenchmarkExportAck::Failed,
        reply => {
            strand(sink, run_id, &format!("the host did not end it: {reply:?}"));
            BenchmarkExportAck::Failed
        }
    }
}

fn strand(sink: &BenchmarkSink, run_id: &str, why: &str) {
    tracing::error!(run_id, why, "a lost benchmark run is still open on the host; later runs are refused");
    sink.stranded.store(true, Ordering::Release);
}

struct FinishJob {
    run: Producer,
    silent: bool,
    samples: Option<PresentSamples>,
    hud_changes: Vec<(u64, pengvin_core::hud::Level)>,
    generated: bool,
}

static FINISHING: Mutex<usize> = Mutex::new(0);
static FINISHED: Condvar = Condvar::new();

fn finished_one() {
    *FINISHING.lock().unwrap_or_else(|error| error.into_inner()) -= 1;
    FINISHED.notify_all();
}

/// Waits, at most as long as one acknowledgement, for runs still flushing before the title ends.
pub(crate) fn await_benchmark_exports() {
    let pending = FINISHING.lock().unwrap_or_else(|error| error.into_inner());
    let _ = FINISHED.wait_timeout_while(pending, ACK_TIMEOUT, |pending| *pending > 0);
}

fn flush_run(job: FinishJob, progress: &FlushProgress) {
    flush_run_on(sink(), job, progress);
}

fn flush_run_on(sink: &BenchmarkSink, job: FinishJob, progress: &FlushProgress) {
    let FinishJob { mut run, silent, samples, hud_changes, generated } = job;
    let run_id = run.id.clone();
    let writing = sink.flush_writes(&mut run, samples, || {});
    if !run.focus_losses.is_empty() {
        let losses = std::mem::take(&mut run.focus_losses);
        sink.event(&mut run, sink.elapsed(), EventKind::FocusRun { losses });
    }
    if let Some(window) = bench_stats::segment_window(run.boundaries.iter().copied(), bench_stats::Segment::Measured) {
        let levels = measured_hud_levels(&hud_changes, window.start_ns, window.end_ns);
        let sampler = (!run.hud_sampler_incomplete).then(|| {
            run.hud_samples.iter().filter_map(|sample| {
                let start_ns = sample.start_ns.max(window.start_ns);
                let end_ns = sample.end_ns.min(window.end_ns);
                (start_ns < end_ns).then_some(HudSamplerSpan { start_ns, end_ns })
            }).collect()
        });
        sink.event(&mut run, sink.elapsed(), EventKind::HudRun { levels, sampler });
    }
    let results = frozen_results(&run_id, run.origin, &mut run.presents, &run.boundaries, hud_changes);
    tracing::info!(
        event = "benchmark_stats_frozen",
        run_id = %run_id,
        samples = results.samples.len(),
        "benchmark stats frozen"
    );
    show_results_unless_silent(silent, results, show_benchmark_results);
    progress.shown.set(!silent);
    benchmark_frame_generation(generated);
    let payload = Message::BenchmarkFlush {
        seq: next_seq(),
        at_ns: sink.elapsed(),
        lost_events: run.lost,
        no_present_progress: run.no_present_progress,
    };
    let flush = || {
        let (delivery, sent) = sink.channel.deliver(&outbound(&run_id, payload));
        progress.flush.set(delivery);
        drop(writing);
        sent
    };
    let reply = sink.acknowledgement(&run_id, flush);
    let acknowledgement = match (progress.flush.get(), reply) {
        (Delivery::Whole, Ok(reply)) if reply == "saved" => BenchmarkExportAck::Saved,
        (Delivery::Whole, Ok(reply)) if reply == "failed" => BenchmarkExportAck::Failed,
        (Delivery::Whole, reply) => {
            tracing::warn!(run_id = %run_id, ?reply, "benchmark export not confirmed");
            BenchmarkExportAck::Unconfirmed
        }
        (delivery, _) => end_lost(sink, &run_id, delivery),
    };
    if !silent {
        update_benchmark_results_export(&run_id, acknowledgement);
    }
}

#[derive(Default)]
struct Memory {
    ram: Option<u64>,
    process_vram: Option<u64>,
    psi: Option<f64>,
    vram: Option<f64>,
    gtt: Option<Gtt>,
}

impl Memory {
    fn read() -> Self {
        let mut sample = Self {
            ram: std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|text| kib(field(&text, "VmRSS:")?)),
            psi: std::fs::read_to_string("/proc/pressure/memory")
                .ok()
                .and_then(|text| psi_some(&text)),
            ..Self::default()
        };
        let mut card = None;
        if let Some((name, clients)) = card_clients(pengvin_gpu::device_pci_pdev().as_deref()) {
            let directory = Path::new("/sys/bus/pci/devices").join(&name);
            sample.process_vram = clients
                .values()
                .try_fold(0u64, |total, bytes| total.checked_add((*bytes)?));
            sample.vram = budget_percent(&directory, "vram");
            sample.gtt = budget_percent(&directory, "gtt").map(|percent| Gtt::Measured { percent });
            card = Some(directory);
        }
        // The NVIDIA driver publishes no GTT budget and its `/dev/nvidia*` nodes carry no
        // `drm-pdev`, so card_clients() alone cannot tell that GTT does not apply there. The
        // Vulkan device answers when the sysfs directory or its vendor file is unavailable.
        let vendor = card_vendor(card.as_deref(), pengvin_gpu::device_vendor_id);
        if gtt_not_applicable(sample.gtt.is_some(), vendor) {
            sample.gtt = Some(Gtt::NotApplicable);
        }
        // amdgpu publishes `mem_info_vram_*`; a proprietary NVIDIA driver does not, so fall back
        // to the driver's budget for this process.
        sample.vram = vram_percent(sample.vram, pengvin_gpu::device_memory_percent);
        sample
    }
}

fn vram_percent(sysfs: Option<f64>, vulkan: impl FnOnce() -> Option<f64>) -> Option<f64> {
    sysfs.or_else(vulkan)
}

const NVIDIA_VENDOR: u32 = 0x10de;

/// Whether the card the process holds a node to is the Vulkan device the title runs on. A hybrid
/// host can keep the display iGPU in fdinfo while the title runs on a discrete NVIDIA GPU whose
/// `/dev/nvidia*` nodes carry no `drm-pdev`; the iGPU's sysfs figures are then not this process's.
/// When the Vulkan slot is unknown (the backend is not up) the sysfs card stays the best guess.
fn same_card(card: &str, vulkan: Option<&str>) -> bool {
    vulkan.is_none_or(|vulkan| vulkan == card)
}

/// GTT cannot be measured and does not apply on the proprietary NVIDIA driver.
fn gtt_not_applicable(measured: bool, vendor: Option<u32>) -> bool {
    !measured && vendor == Some(NVIDIA_VENDOR)
}

/// The card's PCI vendor: the kernel's sysfs attribute when the card was found, else the Vulkan
/// device's vendor ID.
fn card_vendor(directory: Option<&Path>, vulkan: impl FnOnce() -> Option<u32>) -> Option<u32> {
    let sysfs = directory
        .and_then(|directory| std::fs::read_to_string(directory.join("vendor")).ok())
        .and_then(|vendor| u32::from_str_radix(vendor.trim().trim_start_matches("0x"), 16).ok());
    sysfs.or_else(vulkan)
}

fn field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(name).map(str::trim))
}

fn kib(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let number: u64 = parts.next()?.parse().ok()?;
    match parts.next()? {
        "KiB" | "kB" => number.checked_mul(1024),
        _ => None,
    }
}

fn psi_some(text: &str) -> Option<f64> {
    let psi: f64 = field(text, "some ")?
        .split_whitespace()
        .find_map(|word| word.strip_prefix("avg10="))?
        .parse()
        .ok()?;
    (psi.is_finite() && psi >= 0.0).then_some(psi)
}

fn budget_percent(directory: &Path, name: &str) -> Option<f64> {
    let read = |field| {
        std::fs::read_to_string(directory.join(format!("mem_info_{name}_{field}")))
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()
    };
    let total = read("total")?;
    (total > 0).then_some(100.0 * read("used")? as f64 / total as f64)
}

/// A character device on the card: a DRM node under `/dev/dri`, or one of the NVIDIA driver's
/// `/dev/nvidia*` nodes. Components are compared as whole path components, so `/dev/driBy` and
/// `/dev/nvidia0` outside `/dev` do not match.
fn is_gpu_node(path: &Path) -> bool {
    let nvidia = path.parent() == Some(Path::new("/dev"))
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("nvidia"));
    path.starts_with("/dev/dri") || nvidia
}

fn card_clients(selected: Option<&str>) -> Option<(String, BTreeMap<String, Option<u64>>)> {
    struct Found {
        pdev: String,
        client: Option<String>,
        bytes: Option<u64>,
    }
    let mut found = Vec::new();
    let dir = Path::new("/proc/self/fd");
    for fd in std::fs::read_dir(dir).ok()?.flatten() {
        let device = match std::fs::read_link(fd.path()) {
            Ok(device) => device,
            Err(_) => continue,
        };
        if !is_gpu_node(&device) {
            continue;
        }
        let info = PathBuf::from("/proc/self/fdinfo").join(fd.file_name());
        let Ok(text) = std::fs::read_to_string(info) else {
            continue;
        };
        let Some(pdev) = field(&text, "drm-pdev:") else {
            continue;
        };
        found.push(Found {
            pdev: pdev.to_owned(),
            client: field(&text, "drm-client-id:").map(str::to_owned),
            bytes: field(&text, "drm-resident-vram:")
                .or_else(|| field(&text, "drm-memory-vram:"))
                .and_then(kib),
        });
    }
    // A hybrid host can hold nodes for several cards; keep the one the title renders on before
    // deciding the card is ambiguous, so a second DRM card does not drop the probe.
    let card = chosen_card(found.iter().map(|entry| entry.pdev.as_str()), selected)?;
    let mut clients = BTreeMap::new();
    for entry in found {
        if entry.pdev != card {
            continue;
        }
        if let Some(client) = entry.client {
            clients
                .entry(client)
                .and_modify(|existing| {
                    *existing = entry.bytes.or(*existing);
                })
                .or_insert(entry.bytes);
        }
    }
    (!clients.is_empty()).then_some((card, clients))
}

/// The one card the process holds nodes to, after dropping any other adapter the selected Vulkan
/// device has ruled out. `None` while more than one remains, or none does.
fn chosen_card<'a>(
    devices: impl Iterator<Item = &'a str>,
    selected: Option<&str>,
) -> Option<String> {
    let cards: BTreeSet<&str> = devices
        .filter(|pdev| same_card(pdev, selected))
        .collect();
    (cards.len() == 1).then(|| cards.into_iter().next().unwrap().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::benchmark::{PresentOutcome, Verdict, stats};
    use pengvin_gpu::frame::PresentOutcome as GpuOutcome;

    /// A prepared sink writing to `path`, its acknowledgements read from `ack`; it never starts the pump.
    fn file_sink(path: &Path, ack: UnixStream) -> BenchmarkSink {
        BenchmarkSink {
            channel: Box::leak(Box::new(Channel(Mutex::new(File::create(path).expect("channel file"))))),
            ack: Mutex::new(BufReader::new(ack)),
            origin_ns: 0,
            silent: true,
            interactive: true,
            preparations: AtomicU64::new(0),
            prepared: AtomicBool::new(true),
            pump_started: Once::new(),
            pump_alive: AtomicBool::new(false),
            stranded: AtomicBool::new(false),
            sent_lost: AtomicU64::new(0),
            wake: Condvar::new(),
            finish_wake: Condvar::new(),
            writing: Mutex::new(()),
            state: Mutex::default(),
        }
    }

    #[test]
    fn a_flush_waits_for_the_messages_the_pump_is_still_writing() {
        // Arrange: the pump has taken the run's start messages and holds the write turn.
        let dir = tempfile::tempdir().expect("a temporary folder");
        let path = dir.path().join("channel");
        let (ack, _host) = UnixStream::pair().expect("a socket pair");
        let sink = file_sink(&path, ack);
        let mut run = Producer::new("run-1", BenchmarkOrigin::InGame, false);
        run.unsent.push(Message::BenchmarkStartupTimedOut);
        run.unsent.push(Message::BenchmarkFrameGeneration { active: false });
        let writing = sink.try_writing().expect("the write turn");
        let taken = std::mem::take(&mut run.unsent);
        let cooldown = BenchmarkFlightEvent::SegmentEnded { segment: BenchmarkSegment::Cooldown };
        let ended = BenchmarkFlightEvent::RunEnded { outcome: BenchmarkRunOutcome::Completed };

        // Act: the script thread queues the run's end, the flush starts, then the pump writes.
        let woke = take_session_event(&mut run, 10, BenchmarkSessionEvent::Flight(cooldown))
            & take_session_event(&mut run, 11, BenchmarkSessionEvent::Flight(ended));
        let queued = run.unsent.len();
        let (step, steps) = std::sync::mpsc::channel();
        let (first, run) = std::thread::scope(|scope| {
            let flush = scope.spawn(|| {
                let mut run = run;
                let contended = step.clone();
                drop(sink.flush_writes(&mut run, None, move || {
                    contended.send("contended").expect("the test waits");
                }));
                step.send("flushed").expect("the test waits");
                run
            });
            let first = steps.recv().expect("the flush reports a step");
            sink.send_unlocked(writing, "run-1", taken);
            (first, flush.join().expect("the flush"))
        });

        // Assert: the run's end waited in the outbox, and the flush wrote it after the pump's messages.
        assert!(woke, "the pump is woken for the queued events");
        assert_eq!(queued, 2, "the script thread queues the run's end instead of writing it");
        assert_eq!(first, "contended", "the flush waits for the pump's write turn");
        let messages: Vec<Message> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let payload = |k: usize| match &messages[k] {
            Message::BenchmarkRun { run_id, payload } if run_id == "run-1" => payload.as_ref(),
            other => panic!("unexpected message {k}: {other:?}"),
        };
        assert_eq!(messages.len(), 4, "{messages:?}");
        assert_eq!(payload(0), &Message::BenchmarkStartupTimedOut);
        assert_eq!(messages[1], Message::BenchmarkFrameGeneration { active: false });
        for (index, at, kind) in [
            (2, 10, EventKind::SegmentEnded { segment: Segment::Cooldown }),
            (3, 11, EventKind::RunEnded { outcome: RunOutcome::Completed }),
        ] {
            let Message::BenchmarkEvent { event } = payload(index) else { panic!("{messages:?}") };
            assert_eq!(event.at_ns, MonotonicNs(at));
            assert_eq!(event.kind, kind);
        }
        assert_eq!(run.boundaries.len(), 1, "the cooldown end is a boundary");
        assert!(run.unsent.is_empty());
    }

    fn no_samples() -> PresentSamples {
        PresentSamples { samples: Vec::new(), hud_samples: Vec::new(), hud_sampler_incomplete: false, newly_lost_events: 0 }
    }

    #[test]
    fn frame_generation_is_read_where_sampling_stopped_not_when_the_run_finishes() {
        // Arrange: frame generation was held back when the pump's drain stopped sampling.
        let mut run = Producer::new("run-fg", BenchmarkOrigin::InGame, true);
        let stopped = stop_sampling(&mut run, || false, |_| Some(no_samples()));

        // Act: by the run's finish, cooldown let frame generation resume.
        let (samples, generated) = finish_sampling(&mut run, || true, |_| panic!("sampling already stopped"));

        // Assert
        assert!(stopped.is_some() && samples.is_none());
        assert!(!generated, "the reading from the stop covers the measured run");
    }

    fn finish_job(run_id: &str) -> FinishJob {
        FinishJob {
            run: Producer::new(run_id, BenchmarkOrigin::InGame, false),
            silent: false,
            samples: None,
            hud_changes: Vec::new(),
            generated: false,
        }
    }

    #[test]
    fn a_flush_that_panics_before_its_card_shows_one_that_says_the_export_failed() {
        // Arrange: a card that records what it is given.
        static CARDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static EXPORTS: Mutex<Vec<(String, BenchmarkExportAck)>> = Mutex::new(Vec::new());
        let card = Card {
            show: |results| CARDS.lock().unwrap().push(results.run_id),
            update: |run_id, ack| EXPORTS.lock().unwrap().push((run_id.into(), ack)),
            leave: || panic!("a card was shown, so the flight stays"),
            end_lost: |_, _| BenchmarkExportAck::Failed,
        };

        // Act
        flush_shown(finish_job("run-panicked"), card, |_, _| panic!("the flush failed before its card"));

        // Assert: the flight gets a card, and it says the export failed.
        assert_eq!(*CARDS.lock().unwrap(), ["run-panicked"]);
        assert_eq!(*EXPORTS.lock().unwrap(), [("run-panicked".to_owned(), BenchmarkExportAck::Failed)]);
    }

    #[test]
    fn a_card_that_cannot_be_shown_leaves_the_flight_instead_of_aborting() {
        // Arrange: every card panics, as with a poisoned card lock.
        static LEFT: AtomicU64 = AtomicU64::new(0);
        let card = Card {
            show: |_| panic!("the card cannot be shown"),
            update: |_, _| panic!("no card, so no export to update"),
            leave: || {
                LEFT.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            end_lost: |_, _| BenchmarkExportAck::Failed,
        };

        // Act: the flush panics inside its own card.
        flush_shown(finish_job("run-no-card"), card, |job, _| {
            (card.show)(BenchmarkResults {
                run_id: job.run.id,
                origin: BenchmarkOrigin::InGame,
                samples: Vec::new(),
                windows: Vec::new(),
                hud_changes: Vec::new(),
            });
        });

        // Assert: the process is still here, and the flight was left once.
        assert_eq!(LEFT.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_run_lost_before_its_whole_flush_reached_the_host_is_ended_and_one_after_it_is_not() {
        static ENDED: Mutex<Vec<Delivery>> = Mutex::new(Vec::new());
        static EXPORTS: Mutex<Vec<BenchmarkExportAck>> = Mutex::new(Vec::new());
        let card = Card {
            show: |_| {},
            update: |_, ack| EXPORTS.lock().unwrap().push(ack),
            leave: || panic!("a card was shown, so the flight stays"),
            end_lost: |_, delivery| {
                ENDED.lock().unwrap().push(delivery);
                BenchmarkExportAck::Saved
            },
        };
        let cases: [(Delivery, &[Delivery], BenchmarkExportAck); 3] = [
            (Delivery::Nothing, &[Delivery::Nothing], BenchmarkExportAck::Saved),
            (Delivery::Partial, &[Delivery::Partial], BenchmarkExportAck::Saved),
            (Delivery::Whole, &[], BenchmarkExportAck::Failed),
        ];
        for (flush, ended, export) in cases {
            ENDED.lock().unwrap().clear();
            EXPORTS.lock().unwrap().clear();

            flush_shown(finish_job("run-lost"), card, |_, progress| {
                progress.flush.set(flush);
                panic!("the flush failed with {flush:?} of it written");
            });

            // How the lost run ended is what the card shows; a whole flush gets the host's own answer.
            assert_eq!(*ENDED.lock().unwrap(), ended, "{flush:?}");
            assert_eq!(*EXPORTS.lock().unwrap(), [export], "{flush:?}");
        }
    }

    /// A writer that takes `accepts` bytes, then fails.
    struct Breaks {
        accepts: usize,
    }

    impl Write for Breaks {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.accepts == 0 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let count = buf.len().min(self.accepts).min(2);
            self.accepts -= count;
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_line_is_delivered_whole_only_when_every_byte_was_written() {
        let line = b"{\"message\":\"benchmark_flush\"}\n";
        let cases = [
            ("refused at once", 0, Delivery::Nothing),
            ("cut after three bytes", 3, Delivery::Partial),
            ("all but the newline", line.len() - 1, Delivery::Partial),
            ("whole", line.len(), Delivery::Whole),
        ];
        for (case, accepts, want) in cases {
            let (delivery, written) = write_line(&mut Breaks { accepts }, line);
            assert_eq!(delivery, want, "{case}");
            assert_eq!(written.is_ok(), want == Delivery::Whole, "{case}");
        }
    }

    #[test]
    fn a_flush_records_how_much_of_it_reached_the_host() {
        for writable in [true, false] {
            // Arrange: a channel the flush can or cannot write, and the host's answer to a written one.
            let dir = tempfile::tempdir().expect("a temporary folder");
            let path = dir.path().join("channel");
            let (ack, mut host) = UnixStream::pair().expect("a socket pair");
            host.write_all(b"run-sent saved\n").expect("the host answers");
            let mut sink = file_sink(&path, ack);
            if !writable {
                sink.channel = Box::leak(Box::new(Channel(Mutex::new(File::open(&path).expect("read only")))));
            }
            let progress = FlushProgress::default();

            // Act
            flush_run_on(&sink, finish_job("run-sent"), &progress);

            // Assert: an unwritten flush leaves the host's attempt open, and the abandon cannot go either.
            let want = if writable { Delivery::Whole } else { Delivery::Nothing };
            assert_eq!(progress.flush.get(), want, "writable={writable}");
            assert_eq!(sink.stranded.load(Ordering::Acquire), !writable, "writable={writable}");
        }
    }

    #[test]
    fn a_partial_flush_refuses_later_runs_without_writing_after_it() {
        // Arrange: a host that would end the run if asked.
        let dir = tempfile::tempdir().expect("a temporary folder");
        let (ack, mut host) = UnixStream::pair().expect("a socket pair");
        host.write_all(b"run-cut failed\n").expect("the host answers");
        let sink: &'static BenchmarkSink = Box::leak(Box::new(file_sink(&dir.path().join("channel"), ack)));

        // Act
        let export = end_lost(sink, "run-cut", Delivery::Partial);

        // Assert: nothing is framed after a cut line, and the title asks for a restart.
        assert_eq!(export, BenchmarkExportAck::Failed);
        assert!(prepare_on(sink).is_err());
        assert_eq!(std::fs::read_to_string(dir.path().join("channel")).expect("channel"), "");
    }

    #[test]
    fn an_abandon_takes_the_write_turn_before_the_acknowledgement() {
        // Arrange: a flush holds the write turn on its way to its acknowledgement.
        let dir = tempfile::tempdir().expect("a temporary folder");
        let (ack, mut host) = UnixStream::pair().expect("a socket pair");
        host.write_all(b"run-lost failed\n").expect("the host answers");
        let sink = file_sink(&dir.path().join("channel"), ack);
        let writing = sink.try_writing().expect("the write turn");
        let (waiting, waits) = std::sync::mpsc::channel();

        // Act: the abandon starts and waits for the write turn.
        let (ack_free, export) = std::thread::scope(|scope| {
            let abandon = scope.spawn(|| {
                abandon_on(&sink, "run-lost", move || waiting.send(()).expect("the test waits"))
            });
            waits.recv().expect("the abandon waits for the write turn");
            let ack_free = sink.ack.try_lock().is_ok();
            drop(writing);
            (ack_free, abandon.join().expect("the abandon"))
        });

        // Assert: the flush can still take the acknowledgement, so the two cannot wait on each other.
        assert!(ack_free, "the abandon held the acknowledgement while it waited for the write turn");
        assert_eq!(export, BenchmarkExportAck::Failed);
    }

    #[test]
    fn a_host_that_does_not_end_a_lost_run_has_later_runs_refused() {
        let cases = [("failed", BenchmarkExportAck::Failed, false), ("refused", BenchmarkExportAck::Failed, true)];
        for (reply, export, refused) in cases {
            // Arrange: the host's answer is already on the acknowledgement socket.
            let dir = tempfile::tempdir().expect("a temporary folder");
            let (ack, mut host) = UnixStream::pair().expect("a socket pair");
            host.write_all(format!("run-lost {reply}\n").as_bytes()).expect("the host answers");
            let sink: &'static BenchmarkSink = Box::leak(Box::new(file_sink(&dir.path().join("channel"), ack)));

            // Act
            let answered = abandon_on(sink, "run-lost", || {});
            let prepared = prepare_on(sink);

            // Assert
            assert_eq!(answered, export, "{reply}");
            assert_eq!(prepared.is_err(), refused, "{reply}");
            let sent = std::fs::read_to_string(dir.path().join("channel")).expect("channel");
            assert!(sent.contains("benchmark_abandoned"), "{reply}: {sent}");
        }
    }

    #[test]
    fn the_display_check_counts_alt_enter_with_the_page_off() {
        let cases = [
            ("alt+enter, page off", true, false, false, true),
            ("alt+enter, page on", true, true, false, true),
            ("page pick", false, true, true, true),
            ("page pick ignored with the page off", false, false, true, false),
            ("nothing", false, true, false, false),
        ];
        for (case, window, page_on, page, want) in cases {
            assert_eq!(display_changed(window, page_on, || page), want, "{case}");
        }
    }

    #[test]
    fn a_selected_card_is_chosen_before_two_adapters_make_the_probe_ambiguous() {
        let igpu = "0000:00:02.0";
        let dgpu = "0000:03:00.0";
        let cases = [
            ("hybrid, the discrete GPU selected", vec![igpu, dgpu], Some(dgpu), Some(dgpu)),
            ("hybrid, nothing selected", vec![igpu, dgpu], None, None),
            ("only the display card, another selected", vec![igpu], Some(dgpu), None),
            ("single card, nothing selected", vec![igpu], None, Some(igpu)),
        ];
        for (case, devices, selected, want) in cases {
            let got = chosen_card(devices.into_iter(), selected);
            assert_eq!(got.as_deref(), want, "case {case}");
        }
    }

    #[test]
    fn a_card_is_the_selected_one_unless_both_slots_are_known_and_differ() {
        let cases = [
            ("same adapter", "0000:03:00.0", Some("0000:03:00.0"), true),
            ("another adapter", "0000:00:02.0", Some("0000:03:00.0"), false),
            ("the backend is not up", "0000:00:02.0", None, true),
        ];
        for (case, card, vulkan, want) in cases {
            assert_eq!(same_card(card, vulkan), want, "case {case}");
        }
    }

    #[test]
    fn acknowledgement_timeout_cannot_turn_a_late_reply_into_the_next_runs_result() {
        let (mut host, child) = UnixStream::pair().unwrap();
        let mut child = BufReader::new(child);
        host.write_all(b"fixture-1 save").unwrap();

        let error = read_ack(&mut child, "fixture-1", Duration::from_millis(5)).unwrap_err();
        assert!(matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut));

        host.write_all(b"d\nfixture-1 saved\nfixture-2 failed\n").unwrap();
        assert_eq!(read_ack(&mut child, "fixture-2", Duration::from_secs(1)).unwrap(), "failed");
    }

    #[test]
    fn a_silent_run_never_opens_the_results_screen() {
        let results = || pengvin_loader::script_hook::BenchmarkResults {
            run_id: "fixture-1".into(),
            origin: BenchmarkOrigin::CommandLine,
            samples: Vec::new(),
            windows: Vec::new(),
            hud_changes: Vec::new(),
        };
        for (silent, want) in [(true, 0), (false, 1)] {
            let mut shown = 0;
            show_results_unless_silent(silent, results(), |_| shown += 1);
            assert_eq!(shown, want, "silent={silent}");
        }
    }

    #[test]
    fn frozen_report_matches_a_valid_export_even_with_later_hud_presents() {
        let evidence = stats::test_fixture::complete_run(&[16, 20]);
        let mut boundaries = Vec::new();
        let mut presents = Vec::new();
        for event in &evidence.events {
            match event.kind {
                EventKind::Present {
                    present_id,
                    outcome,
                    ..
                } => presents.push(PresentSample {
                    epoch: 0,
                    seq: event.seq,
                    at_ns: event.at_ns.0,
                    present_id: present_id.0,
                    outcome: if outcome == PresentOutcome::Accepted {
                        GpuOutcome::Accepted
                    } else {
                        GpuOutcome::Rejected
                    },
                    draws: 0,
                    urgent_compiles: 0,
                    urgent_links: 0,
                    hold_ns: 0,
                    timing: Default::default(),
                }),
                EventKind::SegmentStarted { segment } | EventKind::SegmentEnded { segment } => {
                    boundaries.push(SegmentBoundary {
                        segment: match segment {
                            Segment::Warmup => bench_stats::Segment::Warmup,
                            Segment::Measured => bench_stats::Segment::Measured,
                            Segment::Cooldown => bench_stats::Segment::Cooldown,
                        },
                        at_ns: event.at_ns.0,
                        started: matches!(event.kind, EventKind::SegmentStarted { .. }),
                    });
                }
                _ => {}
            }
        }
        let last = *presents.last().unwrap();
        for i in [1, 2] {
            presents.push(PresentSample {
                seq: last.seq + 10 + i,
                at_ns: last.at_ns + 5_000_000 * i,
                present_id: last.present_id + i,
                ..last
            });
        }
        presents.reverse();

        let report = frozen_results(
            &evidence.run_id.0,
            BenchmarkOrigin::Landing,
            &mut presents,
            &boundaries,
            Vec::new(),
        );
        assert_eq!(report.origin, BenchmarkOrigin::Landing);

        assert_eq!(
            crate::benchmark::validity::evaluate(&evidence).unwrap(),
            Verdict::Yes
        );
        assert_eq!(report.windows.len(), 3);
        assert_eq!(
            report
                .samples
                .iter()
                .map(|sample| sample.frame_ns)
                .collect::<Vec<_>>(),
            [16_000_000, 20_000_000]
        );
        let export = stats::summarize(&evidence).unwrap().unwrap();
        let hud = bench_stats::segment_stats(&report.samples, bench_stats::Segment::Measured)
            .unwrap()
            .summary;
        assert_eq!(hud.interval_count, export.interval_count);
        assert_eq!(hud.mean_fps, export.mean_fps);
    }

    #[test]
    fn gpu_nodes_are_matched_by_path_component_not_by_string_prefix() {
        let cases = [
            ("nvidia0", "/dev/nvidia0", true),
            ("nvidiactl", "/dev/nvidiactl", true),
            ("render node", "/dev/dri/renderD128", true),
            ("dri directory", "/dev/dri", true),
            ("component prefix", "/dev/driBy", false),
            ("dashed sibling", "/dev/dri-dma", false),
            ("sound node", "/dev/snd/pcmC0D0p", false),
            ("nvidia outside /dev", "/tmp/nvidia0", false),
        ];
        for (name, path, want) in cases {
            assert_eq!(is_gpu_node(Path::new(path)), want, "case {name}");
        }
    }

    #[test]
    fn the_gpu_vendor_comes_from_sysfs_or_the_vulkan_device() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("vendor"), "0x10de\n").unwrap();
        let cases = [
            ("the sysfs card knows", Some(directory.path()), Some(0x1002), Some(0x10de)),
            ("no sysfs card, the Vulkan device knows", None, Some(0x10de), Some(0x10de)),
            ("nothing knows", None, None, None),
        ];
        for (name, card, vulkan, want) in cases {
            assert_eq!(card_vendor(card, || vulkan), want, "case {name}");
        }
    }

    #[test]
    fn nvidia_gtt_is_not_applicable_even_without_a_sysfs_card() {
        let cases = [
            ("NVIDIA, no GTT to measure", false, Some(NVIDIA_VENDOR), true),
            ("NVIDIA, a GTT budget exists", true, Some(NVIDIA_VENDOR), false),
            ("AMD", false, Some(0x1002), false),
            ("vendor unknown", false, None, false),
        ];
        for (name, measured, vendor, want) in cases {
            assert_eq!(gtt_not_applicable(measured, vendor), want, "case {name}");
        }
    }

    #[test]
    fn vram_uses_the_amdgpu_counter_first_and_the_vulkan_budget_when_it_is_missing() {
        let cases = [
            ("amdgpu counter", Some(42.0), Some(7.0), Some(42.0)),
            ("vulkan budget", None, Some(7.0), Some(7.0)),
            ("neither", None, None, None),
        ];
        for (name, sysfs, vulkan, want) in cases {
            assert_eq!(vram_percent(sysfs, || vulkan), want, "case {name}");
        }
    }
}
