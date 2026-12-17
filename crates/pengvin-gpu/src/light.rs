use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, SyncSender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::frame::{CompositionQuery, monotonic_ns};

mod system;
pub use system::System;

const OFF: u8 = 0;
const HISTORY: u8 = 1;
const CAPTURE: u8 = 2;
const SECOND: u64 = 1_000_000;
static MODE: AtomicU8 = AtomicU8::new(OFF);
static ORIGIN: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static MISSING_GPU: AtomicU64 = AtomicU64::new(0);
static EPOCH: AtomicU64 = AtomicU64::new(0);
pub(crate) const QUERY_EPOCH: u64 = u64::MAX;
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static EVENTS: OnceLock<SyncSender<Event>> = OnceLock::new();
static CONTROLS: OnceLock<SyncSender<Control>> = OnceLock::new();

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Batch {
    pub at_us: u64,
    pub trigger_us: Option<u64>,
    pub complete: bool,
    pub frames: Vec<Frame>,
    pub gpu: Vec<Gpu>,
    pub system: Option<System>,
    pub dropped: u64,
    pub missing_gpu: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub at_us: u64,
    pub generated: u64,
    pub confirmed: u64,
    pub timing: Option<Timing>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Timing {
    pub sim_cpu_us: u32,
    pub sim_to_present_us: u32,
    pub queue_us: u32,
    pub display_wait_us: u32,
    pub flip_wait_us: u32,
    pub fence_us: u32,
    pub acquire_us: u32,
    pub present_us: u32,
    pub limiter_us: u32,
    pub anti_lag_us: u32,
    pub urgent_compiles: u32,
    pub urgent_links: u32,
    pub draws: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    GraphicsBatch,
    ComputeBatch,
    Composition,
    Pacer,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gpu {
    pub at_us: u64,
    pub stage: Stage,
    pub duration_us: u32,
    pub queue_delay_us: Option<u32>,
}

enum Event {
    Frame(Frame),
    Gpu(Gpu),
    Query(u64, Stage, Arc<CompositionQuery>),
}

enum Control {
    Toggle(u64),
    Flush(SyncSender<()>),
}

pub(crate) fn enabled() -> bool {
    MODE.load(Relaxed) != OFF
}
pub fn capturing() -> bool {
    MODE.load(Relaxed) == CAPTURE
}
pub fn available() -> bool {
    CONTROLS.get().is_some()
}

fn at_us() -> u64 {
    monotonic_ns().saturating_sub(ORIGIN.load(Relaxed)) / 1000
}
fn micros(ns: u64) -> u32 {
    (ns / 1000).min(u64::from(u32::MAX)) as u32
}

fn send(event: Event) {
    let counter = if matches!(event, Event::Frame(_)) {
        &DROPPED
    } else {
        &MISSING_GPU
    };
    if let Some(tx) = EVENTS.get()
        && tx.try_send(event).is_err()
    {
        counter.fetch_add(1, Relaxed);
    }
}

pub fn toggle() {
    if let Some(tx) = CONTROLS.get()
        && tx.try_send(Control::Toggle(at_us())).is_err()
    {
        tracing::warn!("performance capture unavailable");
    }
}

pub fn flush() {
    if let Some(tx) = CONTROLS.get() {
        let (ack, done) = mpsc::sync_channel(1);
        if tx.try_send(Control::Flush(ack)).is_ok() {
            let _ = done.recv_timeout(Duration::from_millis(250));
        }
    }
}

pub(crate) enum Counter {
    Simulation,
    Work,
    Queue,
    DisplayWait,
    FlipWait,
    Fence,
    Acquire,
    Present,
    Limiter,
    AntiLag,
    Compile,
    Link,
    Confirmed,
}
use Counter::*;
static COUNTERS: [AtomicU64; Confirmed as usize + 1] =
    [const { AtomicU64::new(0) }; Confirmed as usize + 1];

impl Counter {
    pub(crate) fn add(self, value: u64) {
        if enabled() {
            COUNTERS[self as usize].fetch_add(value, Relaxed);
        }
    }
    pub(crate) fn since(self, start: Option<u64>) {
        if let Some(start) = start {
            self.add(monotonic_ns().saturating_sub(start));
        }
    }
    fn take(self) -> u64 {
        COUNTERS[self as usize].swap(0, Relaxed)
    }
}

pub(crate) fn start() -> Option<u64> {
    enabled().then(monotonic_ns)
}

thread_local! {
    static LAST_CPU: std::cell::Cell<(u64,u64)> = const { std::cell::Cell::new((0,0)) };
}

pub(crate) fn simulation() {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) } == 0 {
        let ns = t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64;
        let epoch = EPOCH.load(Relaxed);
        let (old, last) = LAST_CPU.replace((epoch, ns));
        if last != 0 && old == epoch {
            Simulation.add(ns.saturating_sub(last));
        }
    }
}

static LAST_DRAWS: AtomicU64 = AtomicU64::new(0);
static OUTPUT: AtomicU64 = AtomicU64::new(0);
static HDR: AtomicBool = AtomicBool::new(false);

pub(crate) fn rendered(width: u32, height: u32, hdr: bool) {
    if !enabled() {
        return;
    }
    OUTPUT.store((u64::from(width) << 32) | u64::from(height), Relaxed);
    HDR.store(hdr, Relaxed);
    let first = SEQUENCE.fetch_add(1, Relaxed) == 0;
    let draws = crate::d3d12x::drawn();
    let timing = Timing {
        sim_cpu_us: micros(Simulation.take()),
        sim_to_present_us: micros(Work.take()),
        queue_us: micros(Queue.take()),
        display_wait_us: micros(DisplayWait.take()),
        flip_wait_us: micros(FlipWait.take()),
        fence_us: micros(Fence.take()),
        acquire_us: micros(Acquire.take()),
        present_us: micros(Present.take()),
        limiter_us: micros(Limiter.take()),
        anti_lag_us: micros(AntiLag.take()),
        urgent_compiles: Compile.take() as u32,
        urgent_links: Link.take() as u32,
        draws: draws.saturating_sub(LAST_DRAWS.swap(draws, Relaxed)) as u32,
    };
    send(Event::Frame(Frame {
        at_us: at_us(),
        timing: (!first).then_some(timing),
        generated: crate::vk::framegen::generated() + crate::vk::dlssg::generated_frames(),
        confirmed: COUNTERS[Confirmed as usize].load(Relaxed),
    }));
}

pub(crate) fn pacer(duration: u64, delay: u64) {
    if enabled() {
        send(Event::Gpu(Gpu {
            at_us: at_us(),
            stage: Stage::Pacer,
            duration_us: micros(duration),
            queue_delay_us: Some(micros(delay)),
        }));
    }
}

pub(crate) fn sample_gpu(stage: Stage) -> bool {
    static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    if !capturing() {
        return false;
    }
    let n = SEQUENCE.load(Relaxed);
    if n == 0 || !n.is_multiple_of(16) || crate::frame::samples_presents() {
        return false;
    }
    let slot = match stage {
        Stage::GraphicsBatch => 0,
        Stage::ComputeBatch => 1,
        Stage::Composition => 2,
        Stage::Pacer => return false,
    };
    LAST[slot].swap(n, Relaxed) != n
}

pub(crate) fn query(stage: Stage, query: Arc<CompositionQuery>) {
    send(Event::Query(at_us(), stage, query));
}

pub fn install(history: bool, deliver: fn(Batch) -> bool) -> std::io::Result<()> {
    let (events, rx) = mpsc::sync_channel(1024);
    let (controls, commands) = mpsc::sync_channel(8);
    if EVENTS.set(events).is_err() {
        return Ok(());
    }
    ORIGIN.store(monotonic_ns(), Relaxed);
    pengvin_linux::thread::spawn(
        pengvin_linux::thread::Class::Background,
        "pv-light",
        0,
        move || {
            crate::topology::pin_background_worker();
            let mut sampler = system::Sampler::default();
            let mut next = 0;
            let mut trigger: Option<u64> = None;
            let mut pending = Vec::new();
            let baseline = if history { HISTORY } else { OFF };
            MODE.store(baseline, Relaxed);
            loop {
                let command = if enabled() {
                    let wait = trigger.map_or(250_000, |at| {
                        (at + 30 * SECOND).saturating_sub(at_us()).min(250_000)
                    });
                    commands.recv_timeout(Duration::from_micros(wait)).ok()
                } else {
                    commands.recv().ok()
                };
                let now = at_us();
                let mut ack = None;
                let mut complete = trigger.is_some_and(|at| now >= at + 30 * SECOND);
                match command {
                    Some(Control::Toggle(at)) if trigger.is_none() => {
                        if !history {
                            EPOCH.fetch_add(1, Relaxed);
                            SEQUENCE.store(0, Relaxed);
                            for counter in &COUNTERS {
                                counter.store(0, Relaxed);
                            }
                        }
                        trigger = Some(at.max(1));
                        MODE.store(CAPTURE, Relaxed);
                        next = 0;
                        tracing::info!("performance capture started");
                    }
                    Some(Control::Toggle(_)) => complete = true,
                    Some(Control::Flush(done)) => {
                        ack = Some(done);
                        complete = trigger.is_some();
                    }
                    None => {}
                }
                if complete {
                    MODE.store(baseline, Relaxed);
                }
                let mut frames = Vec::new();
                let mut gpu = Vec::new();
                for _ in 0..1024 {
                    match rx.try_recv() {
                        Ok(Event::Frame(frame)) => frames.push(frame),
                        Ok(Event::Gpu(item)) => gpu.push(item),
                        Ok(Event::Query(at, stage, query)) => pending.push((at, stage, query)),
                        Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                    }
                }
                pending.retain(|(at, stage, query)| {
                    match query.duration_ns(now.saturating_sub(*at).saturating_add(250_000) * 1000)
                    {
                        Ok(Some(ns)) => gpu.push(Gpu {
                            at_us: *at,
                            stage: *stage,
                            duration_us: micros(ns),
                            queue_delay_us: None,
                        }),
                        Ok(None) if !complete && now < at + SECOND => return true,
                        _ => {
                            MISSING_GPU.fetch_add(1, Relaxed);
                        }
                    }
                    false
                });
                let system = (now >= next && (history || trigger.is_some())).then(|| {
                    next = now + SECOND;
                    sampler.read()
                });
                if (history || trigger.is_some())
                    && !deliver(Batch {
                        at_us: now,
                        trigger_us: trigger,
                        complete,
                        frames,
                        gpu,
                        system,
                        dropped: DROPPED.swap(0, Relaxed),
                        missing_gpu: MISSING_GPU.swap(0, Relaxed),
                    })
                {
                    MODE.store(OFF, Relaxed);
                    break;
                }
                if complete {
                    trigger = None;
                    if !history {
                        sampler = system::Sampler::default();
                    }
                    tracing::info!("performance capture finished");
                }
                if let Some(done) = ack {
                    MODE.store(OFF, Relaxed);
                    let _ = done.send(());
                    break;
                }
            }
        },
    )?;
    let _ = CONTROLS.set(controls);
    Ok(())
}
