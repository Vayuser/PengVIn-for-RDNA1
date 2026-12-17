use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use anyhow::Result;
use pengvin_gpu::light::{Batch, Frame, Gpu, System};
use serde::{Deserialize, Serialize};

use crate::run::{Reporter, channel::Message};

mod file;
mod report;
pub use file::list;

const SECOND: u64 = 1_000_000;
const FRAMES: usize = 32768;
const STAMPS: usize = 32768;
const WINDOWS: usize = 180;

pub fn install(history: bool) {
    let installed = pengvin_gpu::light::install(history, |batch| {
        crate::CHANNEL.get().is_some_and(|channel| {
            channel
                .write(&Message::Performance {
                    batch: Box::new(batch),
                })
                .is_ok()
        })
    });
    match installed {
        Ok(()) => pengvin_core::hud::on_capture(pengvin_gpu::light::toggle),
        Err(why) => tracing::warn!(%why, "performance capture unavailable"),
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
struct Window {
    start_us: u64,
    end_us: u64,
    frames: u64,
    worst_us: u64,
    min_free_mib: Option<u64>,
}

impl Window {
    fn extend(&mut self, end: u64, frames: u64, worst: u64, free: Option<u64>) {
        self.end_us = end;
        self.frames += frames;
        self.worst_us = self.worst_us.max(worst);
        self.min_free_mib = self.min_free_mib.into_iter().chain(free).min();
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Capture {
    version: String,
    build: String,
    cpu: String,
    threads: usize,
    ram_mib: Option<u64>,
    trigger_us: Option<u64>,
    interrupted: bool,
    frames: VecDeque<Frame>,
    gpu: VecDeque<Gpu>,
    samples: VecDeque<(u64, System)>,
    session: VecDeque<Window>,
    losses: VecDeque<(u64, u64, u64)>,
    reduced: bool,
}

impl Capture {
    fn new() -> Self {
        let cpu = std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|text| {
                text.lines().find_map(|s| {
                    s.strip_prefix("model name")?
                        .split_once(':')
                        .map(|(_, model)| model.trim().chars().take(128).collect())
                })
            });
        let ram_mib = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|text| {
                Some(
                    text.strip_prefix("MemTotal:")?
                        .split_whitespace()
                        .next()?
                        .parse::<u64>()
                        .ok()?
                        / 1024,
                )
            });
        Self {
            version: env!("CARGO_PKG_VERSION").into(),
            build: crate::revision::SHORT.into(),
            cpu: cpu.unwrap_or_default(),
            threads: std::thread::available_parallelism().map_or(0, usize::from),
            ram_mib,
            trigger_us: None,
            interrupted: false,
            losses: VecDeque::new(),
            reduced: false,
            frames: VecDeque::with_capacity(FRAMES),
            gpu: VecDeque::with_capacity(STAMPS),
            samples: VecDeque::with_capacity(128),
            session: VecDeque::with_capacity(WINDOWS),
        }
    }

    fn remember(&mut self, frame: &Frame) {
        let now = frame.at_us;
        let Some(last) = self.frames.back() else {
            return;
        };
        let previous = last.at_us;
        if self
            .session
            .back()
            .is_none_or(|w| previous >= w.start_us + 10 * SECOND)
        {
            if self.session.len() == WINDOWS {
                let first = self
                    .session
                    .iter()
                    .enumerate()
                    .take(WINDOWS - 1)
                    .min_by_key(|(i, w)| self.session[i + 1].end_us - w.start_us)
                    .map_or(0, |(i, _)| i);
                if let Some(next) = self.session.remove(first + 1) {
                    self.session[first].extend(
                        next.end_us,
                        next.frames,
                        next.worst_us,
                        next.min_free_mib,
                    );
                }
            }
            self.session.push_back(Window {
                start_us: previous,
                ..Window::default()
            });
        }
        if let Some(w) = self.session.back_mut() {
            let free = self.samples.back().and_then(|(_, s)| s.vram_free_mib);
            w.extend(now, 1, now.saturating_sub(previous), free);
        }
    }

    fn push(&mut self, batch: &Batch) {
        self.trigger_us = batch.trigger_us;
        let mut missing_frames = batch.dropped;
        let mut missing_gpu = batch.missing_gpu;
        let end = batch
            .frames
            .last()
            .or_else(|| self.frames.back())
            .map_or(batch.at_us, |f| f.at_us);
        let oldest = batch
            .trigger_us
            .unwrap_or(end)
            .min(end)
            .saturating_sub(60 * SECOND);
        self.trim(oldest);
        if let Some(sample) = &batch.system {
            if self.samples.len() == 128 {
                self.samples.pop_front();
            }
            self.samples.push_back((batch.at_us, sample.clone()));
        }
        for frame in &batch.frames {
            self.remember(frame);
            if self.frames.len() == FRAMES {
                self.frames.pop_front();
                missing_frames += 1;
            }
            self.frames.push_back(*frame);
        }
        for stamp in &batch.gpu {
            if self.gpu.len() == STAMPS {
                self.gpu.pop_front();
                missing_gpu += 1;
            }
            self.gpu.push_back(*stamp);
        }
        if missing_frames != 0 || missing_gpu != 0 {
            if self.losses.len() == 512 {
                self.losses.pop_front();
            }
            self.losses
                .push_back((batch.at_us, missing_frames, missing_gpu));
        }
    }

    fn trim(&mut self, oldest: u64) {
        while self.losses.front().is_some_and(|(at, _, _)| *at < oldest) {
            self.losses.pop_front();
        }
        while self.frames.front().is_some_and(|f| f.at_us < oldest) {
            self.frames.pop_front();
        }
        while self.samples.front().is_some_and(|(at, _)| *at < oldest) {
            self.samples.pop_front();
        }
        while self.gpu.front().is_some_and(|g| g.at_us < oldest) {
            self.gpu.pop_front();
        }
    }

    pub fn lead_seconds(&self) -> Option<f64> {
        let lead = self.trigger_us?.checked_sub(self.frames.front()?.at_us)?;
        Some(lead as f64 / SECOND as f64)
    }

    pub fn open(path: &Path) -> Result<Self> {
        file::open(path)
    }
    pub fn export(&self, path: &Path) -> Result<()> {
        file::export(self, path)
    }
}

pub struct History {
    run: String,
    history: bool,
    ring: Option<Capture>,
    saving: Option<std::thread::JoinHandle<Result<PathBuf>>>,
}

impl History {
    pub fn new(run: &str, history: bool) -> Self {
        Self {
            run: run.into(),
            history,
            ring: None,
            saving: None,
        }
    }

    fn saved(&mut self, reporter: &Reporter) {
        if let Some(writer) = self.saving.take() {
            match writer.join() {
                Ok(Ok(path)) => reporter.note(&format!("Performance capture: {}", path.display())),
                Ok(Err(error)) => {
                    reporter.note(&format!("Could not save performance capture: {error}"))
                }
                Err(_) => reporter.note("Could not save performance capture."),
            }
        }
    }

    pub fn receive(&mut self, batch: &Batch, reporter: &Reporter) {
        if self.saving.as_ref().is_some_and(|w| w.is_finished()) {
            self.saved(reporter);
        }
        let ring = self.ring.get_or_insert_with(Capture::new);
        ring.push(batch);
        if batch.complete {
            let clip = if self.history {
                let clip = ring.clone();
                ring.trigger_us = None;
                if let Some(last) = ring.frames.back() {
                    ring.trim(last.at_us.saturating_sub(60 * SECOND));
                }
                clip
            } else {
                self.ring.take().unwrap()
            };
            if clip.frames.len() < 2 {
                reporter.note("Capture ended before two frames were available.");
                return;
            }
            self.saved(reporter);
            let run = self.run.clone();
            match std::thread::Builder::new()
                .name("pv-capture".into())
                .spawn(move || file::save(&run, clip))
            {
                Ok(writer) => self.saving = Some(writer),
                Err(error) => reporter.note(&format!("Could not start capture writer: {error}")),
            }
        }
    }

    pub fn finish(mut self, reporter: &Reporter) {
        self.saved(reporter);
        if let Some(mut clip) = self.ring.take()
            && clip.frames.len() >= 2
        {
            clip.interrupted = clip.trigger_us.is_some();
            match file::save(&self.run, clip) {
                Ok(path) => reporter.note(&format!("Performance capture: {}", path.display())),
                Err(error) => {
                    reporter.note(&format!("Could not save performance capture: {error}"))
                }
            }
        }
    }
}

#[derive(clap::Args)]
pub struct Cli {
    file: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

pub fn read(cli: Cli) -> Result<()> {
    if let Some(path) = cli.file {
        let capture = Capture::open(&path)?;
        let report = capture.report();
        if cli.json {
            println!("{}", serde_json::json!({"report":report,"capture":capture}));
        } else {
            println!("{report}");
        }
    } else if cli.json {
        println!("{}", serde_json::to_string(&list())?);
    } else {
        for path in list() {
            println!("{}", path.display());
        }
    }
    Ok(())
}
