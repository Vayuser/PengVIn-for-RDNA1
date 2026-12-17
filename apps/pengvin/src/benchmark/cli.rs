use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use clap::Parser as _;
use pengvin_loader::flight_check;
use serde::Serialize;

use super::{
    Event, EventKind, Evidence, FlushOutcome, MonotonicNs, Report, RouteQualification, RunId,
    RunOutcome, SCHEMA_VERSION, Segment, Verdict, export, stats, validity,
};
use crate::run;
use crate::run::channel::Message;
use crate::run::child::{self, Exit, Ran, Stop, Supervision};
use crate::run::failure::{At, Failure};
use crate::run::precompile::{self, Passed};
use crate::run::report::{Event as Lifecycle, Phase as LifecyclePhase, Reporter, Stage as LifecycleStage};
use crate::run::session::{
    Certificate, ResultsPresentation, RouteSelection, Session, export_directory, valid_run_id,
};
use crate::settings::{Flag, Precompile, Settings, SettingsLayer};

#[derive(clap::Parser)]
pub(crate) struct Cli {
    #[command(flatten)]
    config: run::Config,
    /// Run an authored camera route for diagnostics. These runs are ineligible.
    #[arg(long, value_name = "FILE")]
    route: Option<PathBuf>,
    /// Which shaders compile before the title starts.
    #[arg(long, value_enum)]
    precompile: Option<Precompile>,
    /// Write the shareable JSON export to this path.
    #[arg(long, value_name = "FILE")]
    export: Option<PathBuf>,
    /// Show the full-screen results after the run and exit after 60 s idle.
    #[arg(long)]
    results: bool,
    /// Emit benchmark lifecycle and evidence events as JSON lines.
    #[arg(long, global = true)]
    json: bool,
    /// Seconds to wait for the title to enter the route warmup.
    #[arg(long, default_value_t = 180, value_parser = clap::value_parser!(u32).range(1..))]
    startup_timeout: u32,
    /// Maximum seconds for each attempt after the title starts, including warmup and cooldown.
    #[arg(long, default_value_t = 900, value_parser = clap::value_parser!(u32).range(1..))]
    timeout: u32,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Check the embedded route offline, or inspect a supplied route and its geometry.
    CheckRoute {
        route: Option<PathBuf>,
        /// The offline geometry evidence for this route.
        #[arg(long, requires = "route")]
        geometry: Option<PathBuf>,
    },
    /// Install a certificate using the saved evidence for a completed embedded flight.
    Certify { run_id: String },
    /// Export the report for a specific completed attempt.
    Export {
        run_id: String,
        destination: PathBuf,
    },
}

pub(crate) fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let reporter = Reporter::new(cli.json);
    run_with(cli, &reporter)
}

/// The benchmark `pengvin gui` starts: the checkout's own benchmark, on the profile the window shows.
pub(crate) fn from_gui(profile: Option<&str>) -> Result<Cli, String> {
    let mut args = vec!["pengvin benchmark".to_owned()];
    if let Some(profile) = profile {
        args.push(format!("--profile={profile}"));
    }
    Cli::try_parse_from(args).map_err(|error| error.to_string())
}

/// Runs a benchmark whose events go to `reporter` instead of the terminal, as the window wants them.
pub(crate) fn run_with(cli: Cli, reporter: &Reporter) -> anyhow::Result<ExitCode> {
    let result = match &cli.command {
        Some(Command::CheckRoute { route, geometry }) => {
            let (passes, bytes) = route_report(route.as_deref(), geometry.as_deref())?;
            std::io::Write::write_all(&mut std::io::stdout().lock(), &bytes)?;
            return Ok(if passes {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Some(Command::Export {
            run_id,
            destination,
        }) => export_run(&cli, run_id, destination),
        Some(Command::Certify { run_id }) => certify_run(&cli, run_id),
        None => launch(&cli, reporter),
    };
    Ok(result.unwrap_or_else(|failure| run::refused(reporter, &[failure])))
}

fn route_report(route: Option<&Path>, geometry: Option<&Path>) -> anyhow::Result<(bool, Vec<u8>)> {
    let report = match route {
        Some(route) => flight_check::check_route(route, geometry)?,
        None => flight_check::check_builtin_route()?,
    };
    let passes = if route.is_some() {
        report.passes()
    } else {
        report.motion_passes()
    };
    let mut bytes = serde_json::to_vec(&report)?;
    bytes.push(b'\n');
    Ok((passes, bytes))
}

fn certify_run(cli: &Cli, run_id: &str) -> Result<ExitCode, Failure> {
    if !valid_run_id(run_id) {
        return Err(Failure::Config("invalid benchmark run ID".into()));
    }
    let resolved = cli.config.asked(None, None)?.resolve()?;
    let build = super::provenance::title_build_id(&resolved.settings)
        .ok_or_else(|| Failure::Config("cannot identify the configured title build".into()))?;
    Certificate::certify(&pengvin_core::paths::data_home(), run_id, &build)?;
    Ok(ExitCode::SUCCESS)
}

fn launch(cli: &Cli, reporter: &Reporter) -> Result<ExitCode, Failure> {
    let manual = cli.route.as_ref().map(pengvin_core::paths::Place::new);
    let certificate = manual
        .is_none()
        .then(|| Certificate::installed(reporter))
        .flatten();
    let route = manual.as_deref().map_or(
        RouteSelection::BuiltIn(certificate.as_ref()),
        RouteSelection::Manual,
    );
    let mut asked = cli.config.asked(None, cli.precompile)?;
    let mut layer = SettingsLayer::default();
    layer.display.frame_generation = Some(false);
    layer.display.xefg = Some(false);
    layer.display.dlss_frame_generation = Some(pengvin_gpu::vk::dlssg::Mode::Off);
    layer.display.depth_of_field = Some(true);
    layer.dev.script.benchmark_flight =
        Some(Some(manual.clone().unwrap_or_else(|| {
            pengvin_core::paths::Place::new("embedded-benchmark-route")
        })));
    asked.flags.push(Flag {
        name: if manual.is_some() {
            "--route"
        } else {
            "benchmark"
        }
        .into(),
        layer,
    });
    let session = match Session::open(&asked, "pengvin benchmark", Some(reporter)) {
        Ok(session) => session,
        Err(failures) => return Ok(run::refused(reporter, &failures)),
    };

    let session_id = new_run_id()?.0;
    let logs = &session.plan.settings.paths.logs;
    let log_path = logs.join(format!("{session_id}.log"));
    let log = File::options()
        .write(true)
        .create_new(true)
        .open(&log_path)
        .at(log_path.display())?;
    reporter.event(Lifecycle::SessionStarted {
        session_id: session_id.clone(),
        profile: session.resolved.profile.clone(),
        log: log_path.clone(),
    });
    for note in &session.plan.notes {
        reporter.note(note.message());
    }
    let unit = format!("pengvin-shaders-{}", std::process::id());
    let passed = precompile::pass(
        &session.plan.steps(),
        session.plan.settings.run.precompile,
        Some(&unit),
        reporter,
        Some(&log),
    );
    let mut host = session.arm(session_id, route, cli.export.as_deref(), reporter)?;
    host.set_presentation(if cli.results {
        ResultsPresentation::Screen
    } else {
        ResultsPresentation::Silent
    });
    let (ran, before_title) = match passed {
        Ok(Passed::Done) => {
            let mut title = run::title_spec(&session.plan, &session.resolved, &[], None);
            host.wire(&mut title);
            reporter.event(Lifecycle::Phase {
                phase: LifecyclePhase::Title,
                state: LifecycleStage::Started,
                code: None,
            });
            let started = now_ns();
            let stop = || {
                // One snapshot: the phase and both clocks describe the same attempt.
                let times = host.stop_times(started, now_ns());
                deadline(
                    child::stopped(),
                    times.attempt,
                    times.startup,
                    times.phase,
                    cli.startup_timeout,
                    cli.timeout,
                )
            };
            let ran = child::supervised(
                &title,
                reporter,
                Some(&log),
                Supervision {
                    heard: &|message, lost| host.heard(message, lost),
                    stop: &stop,
                },
            );
            (ran, None)
        }
        Ok(Passed::Interrupted) => (Ok(None), Some(Status::Cancelled)),
        Ok(Passed::Failed) => (Ok(None), Some(Status::PrecompileFailed)),
        Err(failure) => {
            reporter.note(failure.message());
            (Ok(None), Some(Status::PrecompileFailed))
        }
    };
    let code = host.finish(&ran, true, before_title).unwrap_or(1);
    if before_title.is_none() {
        reporter.event(Lifecycle::Phase {
            phase: LifecyclePhase::Title,
            state: LifecycleStage::Finished,
            code: ran
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .map(|ran| ran.exit.code()),
        });
    }
    if let Err(failure) = ran {
        reporter.note(failure.message());
    }
    log.sync_all().at(log_path.display())?;
    Ok(ExitCode::from(code))
}

pub(crate) fn new_run_id() -> Result<RunId, Failure> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .at("benchmark run ID")?;
    Ok(RunId(format!("{:032x}", u128::from_be_bytes(bytes))))
}

fn record_path(logs: &Path, run_id: &str) -> Result<PathBuf, Failure> {
    if run_id.len() != 32
        || !run_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Failure::Config(
            "expected a 32-digit hexadecimal benchmark run ID".into(),
        ));
    }
    Ok(logs.join(format!("{run_id}.benchmark.json")))
}

fn export_run(cli: &Cli, run_id: &str, destination: &Path) -> Result<ExitCode, Failure> {
    if valid_run_id(run_id) {
        export_path(
            &export_directory().join(format!("{run_id}.json")),
            run_id,
            destination,
        )?;
    } else {
        let resolved = cli.config.asked(None, None)?.resolve()?;
        export_record(&resolved.settings.paths.logs, run_id, destination)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn export_record(logs: &Path, run_id: &str, destination: &Path) -> Result<(), Failure> {
    export_path(&record_path(logs, run_id)?, run_id, destination)
}

fn export_path(path: &Path, run_id: &str, destination: &Path) -> Result<(), Failure> {
    let file = File::open(path).at(path.display())?;
    let report: Report = serde_json::from_reader(file).map_err(tool_failure)?;
    if report.evidence.run_id.0 != run_id {
        return Err(Failure::Tool(
            "benchmark report does not match the requested run ID".into(),
        ));
    }
    export::write(&report, destination).map_err(tool_failure)
}

fn deadline(
    cancelled: bool,
    attempt_elapsed: Duration,
    startup_elapsed: Duration,
    phase: Option<Segment>,
    startup: u32,
    limit: u32,
) -> Option<Stop> {
    if cancelled {
        return Some(Stop::Cancelled);
    }
    if phase.is_none() && startup_elapsed >= Duration::from_secs(u64::from(startup.min(limit))) {
        return Some(Stop::StartupTimeout);
    }
    if attempt_elapsed >= Duration::from_secs(u64::from(limit)) {
        return Some(if phase == Some(Segment::Warmup) {
            Stop::WarmupTimeout
        } else {
            Stop::Timeout
        });
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Completed,
    Cancelled,
    TimedOut,
    NoGameplay,
    WarmupTimeout,
    WarmupIncomplete,
    TitleFailed,
    PrecompileFailed,
    DeviceLost,
    FlightInterrupted,
    NoPresentProgress,
    IncompleteEvidence,
    ExportFailed,
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

pub(crate) fn collect(
    evidence: &mut Evidence,
    ran: Option<Ran>,
    cancelled: bool,
    at_ns: u64,
    faults: Option<u64>,
    certified_build: &str,
) -> Status {
    let (exit, stop, messages, transport_errors) = ran.map_or((None, None, Vec::new(), 0), |ran| {
        (Some(ran.exit), ran.stop, ran.said, ran.transport_errors)
    });
    let mut memory = Vec::new();
    let mut device_lost = false;
    let mut loaded_title = None;
    let mut flight = None;
    let mut flush = None;
    let mut phase = None;
    let mut startup_timed_out = false;
    let mut malformed = transport_errors != 0;
    for message in messages {
        match message {
            Message::BenchmarkRoute { hash } => {
                malformed |= evidence.route_hash.replace(hash).is_some()
            }
            Message::BenchmarkTitle { build_id } => {
                malformed |= loaded_title.replace(build_id).is_some()
            }
            Message::BenchmarkEvent { event } => {
                match event.kind {
                    EventKind::SegmentStarted { segment } => phase = Some(segment),
                    EventKind::RunEnded { outcome } => {
                        malformed |= flight.replace(outcome).is_some()
                    }
                    _ => {}
                }
                malformed |= flush.is_some();
                evidence.events.push(event);
            }
            Message::BenchmarkMemory {
                event,
                psi,
                vram,
                gtt,
            } => {
                malformed |= flush.is_some() || !matches!(event.kind, EventKind::Resources { .. });
                memory.push((event.at_ns, psi, vram, gtt));
                evidence.events.push(event);
            }
            Message::BenchmarkFlush {
                seq,
                at_ns,
                lost_events,
                no_present_progress,
            } => {
                malformed |= flush
                    .replace((seq, at_ns, lost_events, no_present_progress))
                    .is_some();
            }
            Message::DeviceLost { .. } => device_lost = true,
            Message::BenchmarkStartupTimedOut => startup_timed_out = true,
            Message::BenchmarkMenu { graphics } => {
                if let Some(snapshot) = evidence.launch_snapshot.as_mut() {
                    malformed |= snapshot.menu.replace(graphics).is_some();
                }
            }
            Message::BenchmarkDisplayChanged { changed } => evidence.checks.display_changed = Some(changed),
            Message::BenchmarkDisplay {
                output,
                render,
                upscaler,
                frame_generation,
            } => evidence.provenance.record_display(output, render, upscaler, frame_generation),
            Message::BenchmarkFrameGeneration { active } => {
                evidence.provenance.frame_generation = Some(active);
            }
            _ => {}
        }
    }
    if matches!(
        evidence.requirements.qualification,
        RouteQualification::OfflineCertified { .. }
    ) && loaded_title.as_deref() != Some(certified_build)
    {
        evidence.requirements.qualification = RouteQualification::Uncertified;
    }
    evidence.provenance.title_build_id = loaded_title;
    evidence.events.sort_by_key(|event| event.seq);
    evidence.checks.card_faults = faults;
    if let Some((start, end)) = stats::measured_window(evidence) {
        for (_, psi, vram, gtt) in memory
            .into_iter()
            .filter(|(at, ..)| start <= *at && *at < end)
        {
            peak(&mut evidence.checks.peak_psi_some_avg10, psi);
            peak(&mut evidence.checks.peak_vram_percent, vram);
            use super::Gtt;
            if let Some(sample) = gtt {
                evidence.checks.peak_gtt = match (evidence.checks.peak_gtt, sample) {
                    (Some(Gtt::Measured { percent: old }), Gtt::Measured { percent }) => {
                        Some(Gtt::Measured {
                            percent: old.max(percent),
                        })
                    }
                    (Some(old @ Gtt::Measured { .. }), Gtt::NotApplicable) => Some(old),
                    (_, sample) => Some(sample),
                };
            }
        }
    }

    let (status, forced) = match (stop, exit, phase, flight, flush) {
        _ if device_lost => (Status::DeviceLost, Some(RunOutcome::DeviceLost)),
        _ if cancelled || stop == Some(Stop::Cancelled) => {
            (Status::Cancelled, Some(RunOutcome::Interrupted))
        }
        (Some(Stop::StartupTimeout), ..) => (Status::NoGameplay, Some(RunOutcome::Interrupted)),
        _ if startup_timed_out => (Status::NoGameplay, Some(RunOutcome::Interrupted)),
        (Some(Stop::WarmupTimeout), ..) => (Status::WarmupTimeout, Some(RunOutcome::Interrupted)),
        (Some(Stop::Timeout), ..) => (Status::TimedOut, Some(RunOutcome::Interrupted)),
        (_, Some(Exit::Signal(_) | Exit::Code(1..)), ..) | (_, None, ..) => {
            (Status::TitleFailed, Some(RunOutcome::TitleFailed))
        }
        (_, _, _, Some(RunOutcome::Interrupted), _) => (Status::FlightInterrupted, None),
        (_, _, _, Some(RunOutcome::Completed), Some((_, _, _, true))) => {
            (Status::NoPresentProgress, None)
        }
        (_, _, None, _, _) => (Status::NoGameplay, None),
        (_, _, Some(Segment::Warmup), _, _) => (Status::WarmupIncomplete, None),
        (_, _, _, Some(RunOutcome::Completed), Some(_)) if !malformed => (Status::Completed, None),
        _ => (Status::IncompleteEvidence, None),
    };
    if let Some(outcome) = forced
        && !force_end(&mut evidence.events, at_ns, outcome)
    {
        malformed |= flush.is_some();
    }
    if let Some((seq, at_ns, lost_events, no_progress)) = flush {
        let conflicting_progress = no_progress
            && stats::measured_window(evidence)
                .is_some_and(|window| !stats::intervals(evidence, window).is_empty());
        let outcome = if malformed || conflicting_progress || flight.is_none() || stop.is_some() {
            FlushOutcome::Incomplete
        } else {
            FlushOutcome::Complete
        };
        evidence.events.push(Event {
            seq,
            at_ns,
            kind: EventKind::Flush {
                outcome,
                lost_events: lost_events
                    .max(transport_errors)
                    .max(sequence_gaps(&evidence.events, seq)),
            },
        });
    } else {
        incomplete_flush(&mut evidence.events, at_ns, transport_errors);
    }
    status
}

fn sequence_gaps(events: &[Event], terminal_seq: u64) -> u64 {
    let mut previous: u64 = 0;
    let mut missing = 0;
    for seq in events
        .iter()
        .map(|event| event.seq)
        .chain(std::iter::once(terminal_seq))
    {
        missing += seq.saturating_sub(previous.saturating_add(1));
        previous = previous.max(seq);
    }
    missing
}

pub(crate) fn incomplete_flush(events: &mut Vec<Event>, at_ns: u64, transport_errors: u64) {
    let seq = next_after(events);
    let lost_events = transport_errors.max(sequence_gaps(events, seq));
    events.push(Event {
        seq,
        at_ns: MonotonicNs(at_ns),
        kind: EventKind::Flush {
            outcome: FlushOutcome::Incomplete,
            lost_events,
        },
    });
}

fn next_after(events: &[Event]) -> u64 {
    events.last().map_or(1, |event| event.seq.saturating_add(1))
}

fn peak(peak: &mut Option<f64>, sample: Option<f64>) {
    if let Some(sample) = sample {
        *peak = Some(peak.map_or(sample, |old| old.max(sample)));
    }
}

pub(crate) fn force_end(events: &mut Vec<Event>, at_ns: u64, outcome: RunOutcome) -> bool {
    if let Some(end) = events
        .iter_mut()
        .rfind(|event| matches!(event.kind, EventKind::RunEnded { .. }))
    {
        end.kind = EventKind::RunEnded { outcome };
        return true;
    }
    let seq = next_after(events);
    events.push(Event {
        seq,
        at_ns: MonotonicNs(at_ns),
        kind: EventKind::RunEnded { outcome },
    });
    false
}

pub(crate) fn exit_code(status: Status, verdict: &Verdict) -> u8 {
    match (status, verdict) {
        (Status::Completed, Verdict::Yes) => 0,
        (Status::Cancelled, _) => 130,
        (Status::TimedOut | Status::WarmupTimeout, _) => 124,
        _ => 1,
    }
}

pub(crate) fn report(evidence: Evidence, status: Status) -> Result<(Report, Status), Failure> {
    let verdict = validity::evaluate(&evidence).map_err(tool_failure)?;
    let status = match (status, &verdict) {
        (Status::Completed, Verdict::No { reasons })
            if reasons.iter().all(|reason| reason.missing_evidence()) =>
        {
            Status::IncompleteEvidence
        }
        _ => status,
    };
    let statistics = match verdict {
        Verdict::Yes => stats::summarize(&evidence).map_err(tool_failure)?,
        Verdict::No { .. } => stats::per_segment(&evidence)
            .into_iter()
            .find(|segment| segment.segment == Segment::Measured)
            .and_then(|segment| segment.statistics),
    };
    Ok((
        Report {
            schema_version: SCHEMA_VERSION,
            evidence,
            verdict,
            statistics,
        },
        status,
    ))
}

pub(crate) fn blocker(settings: &Settings) -> Option<&'static str> {
    if cfg!(feature = "diagnostics") || pengvin_probe::ON {
        Some("Benchmarks require a build without instrumentation.")
    } else if settings.display.hud {
        Some("Turn off MangoHud to run a benchmark.")
    } else if !instruments_off(settings) {
        Some("Disable diagnostic tools and Vulkan overlays to run a benchmark.")
    } else {
        None
    }
}

pub(crate) fn instruments_off(settings: &Settings) -> bool {
    !cfg!(feature = "diagnostics")
        && !pengvin_probe::ON
        && settings.dev.threads_log.is_none()
        && !settings.dev.hold_watchdog
        && !settings.dev.marks
        && settings.dev.present_limit.is_none()
        && settings.dev.mod_menu.is_none()
        && settings.dev.script.geometry_probe.is_none()
        && !settings.display.hud
        && settings.dev.keys.always.is_none()
        && settings.dev.keys.world.is_none()
        && !settings.driver.env.keys().any(|key| {
            key.as_str() == "VK_INSTANCE_LAYERS" || key.as_str() == "VK_LOADER_LAYERS_ENABLE"
        })
        && !settings
            .driver
            .env
            .iter()
            .any(|(key, value)| key.as_str() == "MANGOHUD" && value == "1")
}

pub(crate) fn tool_failure(error: impl std::fmt::Display) -> Failure {
    Failure::Tool(error.to_string())
}

pub(crate) fn now_ns() -> u64 {
    pengvin_linux::clock::monotonic().as_nanos() as u64
}

pub(crate) struct Journal(String);

impl Journal {
    fn read(args: &[&str]) -> Option<Vec<serde_json::Value>> {
        let output = std::process::Command::new("journalctl")
            .args([
                "--boot",
                "--dmesg",
                "--quiet",
                "--no-pager",
                "--output=json",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = std::str::from_utf8(&output.stdout).ok()?;
        text.lines()
            .map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    pub(crate) fn open() -> Option<Self> {
        let entries = Self::read(&["--lines=1"])?;
        Some(Self(entries.last()?.get("__CURSOR")?.as_str()?.to_owned()))
    }

    pub(crate) fn faults(&self, start_ns: u64, end_ns: u64) -> Option<u64> {
        let entries = Self::read(&["--cursor", &self.0])?;
        let (baseline, subsequent) = entries.split_first()?;
        if baseline.get("__CURSOR")?.as_str()? != self.0 {
            return None;
        }
        let mut faults = 0;
        for entry in subsequent {
            let at = entry
                .get("__MONOTONIC_TIMESTAMP")?
                .as_str()?
                .parse::<u64>()
                .ok()?
                .checked_mul(1000)?;
            if start_ns <= at
                && at <= end_ns
                && entry
                    .get("MESSAGE")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(card_fault)
            {
                faults += 1;
            }
        }
        Some(faults)
    }
}

fn card_fault(message: &str) -> bool {
    let text = message.to_ascii_lowercase();
    text.contains("gpu reset")
        || text.contains("gpu fault")
        || text.contains("nvrm: xid")
        || text.contains("page fault") && (text.contains("amdgpu") || text.contains("vmhub"))
        || text
            .split_once("ring ")
            .is_some_and(|(_, rest)| rest.contains(" timeout"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::benchmark::stats::test_fixture::{MEASURED_START, complete_run};
    use crate::benchmark::{Gtt, Reason, RunChecks, provenance};
    use crate::run::session::take_run_lock;
    use crate::run::spec::Spec;

    const BUILD: &str = "pe-00000001-00000002-fixture";

    #[test]
    fn the_gui_can_benchmark_a_profile_with_a_leading_hyphen() {
        let cli = from_gui(Some("-fixture")).unwrap();
        let asked = cli.config.asked(None, None).unwrap();

        assert_eq!(asked.profile.as_deref(), Some("-fixture"));
    }

    #[test]
    fn embedded_route_check_reproduces_the_committed_motion_report() {
        let (passes, bytes) = route_report(None, None).unwrap();
        assert!(passes);
        let produced: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let committed: serde_json::Value =
            serde_json::from_slice(crate::run::session::OFFLINE_ROUTE_REPORT).unwrap();
        assert!(
            reports_match(&produced, &committed),
            "the check no longer reproduces the committed motion report"
        );
        // The RTX 5090 run produced these two for max_lateral_jerk_mps3: one ULP apart, same route.
        assert!(reports_match(
            &serde_json::json!(45.101273184489436),
            &serde_json::json!(45.10127318448943)
        ));
        assert!(!reports_match(
            &serde_json::json!(45.101273184489436),
            &serde_json::json!(45.2)
        ));
    }

    /// Same document, allowing a number to differ by floating-point rounding: the last decimal of a
    /// metric can land one ULP apart on another host's arithmetic without the route changing.
    fn reports_match(produced: &serde_json::Value, committed: &serde_json::Value) -> bool {
        use serde_json::Value;

        match (produced, committed) {
            (Value::Number(a), Value::Number(b)) => match (a.as_f64(), b.as_f64()) {
                (Some(a), Some(b)) => {
                    let scale = a.abs().max(b.abs()).max(1.0);
                    (a - b).abs() <= 1e-12 * scale
                }
                _ => a == b,
            },
            (Value::Array(a), Value::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| reports_match(a, b))
            }
            (Value::Object(a), Value::Object(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|(key, value)| b.get(key).is_some_and(|b| reports_match(value, b)))
            }
            (a, b) => a == b,
        }
    }

    #[test]
    fn a_fresh_host_clock_still_times_the_first_startup_window() {
        // Before the first BenchmarkStarted the host has no attempt yet; the startup window must
        // still run from the launch so a title that hangs at boot is killed.
        let times = crate::run::session::HostClock::default().stop_times(0, 181_000_000_000);
        assert_eq!(times.phase, None);
        assert_eq!(
            deadline(false, times.attempt, times.startup, times.phase, 180, 900),
            Some(Stop::StartupTimeout)
        );
    }

    #[test]
    fn a_restarted_flight_gets_fresh_startup_and_overall_windows() {
        let cases = [
            (
                "restarted attempt inside the startup window",
                Duration::from_secs(5),
                Duration::from_secs(5),
                None,
                180,
                600,
                None,
            ),
            (
                "restarted attempt past the startup window",
                Duration::from_secs(5),
                Duration::from_secs(181),
                None,
                180,
                600,
                Some(Stop::StartupTimeout),
            ),
            (
                "measured attempt past the overall limit",
                Duration::from_secs(700),
                Duration::from_secs(5),
                Some(Segment::Measured),
                180,
                600,
                Some(Stop::Timeout),
            ),
        ];
        for (case, elapsed, startup_elapsed, phase, startup, limit, expected) in cases {
            assert_eq!(
                deadline(false, elapsed, startup_elapsed, phase, startup, limit),
                expected,
                "{case}"
            );
        }
    }

    fn fake_child(messages: &[Message], action: &str, watch: Supervision<'_>) -> Ran {
        let _serial = crate::run::TEST_SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("fake-title");
        let mut script = String::from("#!/bin/sh\n");
        for message in messages {
            let line = serde_json::to_string(message)
                .unwrap()
                .replace('\'', "'\\''");
            script.push_str(&format!("printf '%s\\n' '{line}' >\"/proc/self/fd/$5\"\n"));
        }
        script.push_str(action);
        fs::write(&executable, script).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let spec = Spec {
            unit: None,
            exe: executable,
            command: "title",
            env: Default::default(),
            handoff: (),
            channel: true,
            inherit: vec![],
            tail: vec![],
        };
        child::supervised(&spec, &Reporter::new(false), None, watch)
            .unwrap()
            .unwrap()
    }

    fn simulated_flight(evidence: &mut Evidence, no_present_progress: bool) -> Vec<Message> {
        let mut messages = vec![
            Message::BenchmarkRoute {
                hash: evidence.route_hash.take().unwrap(),
            },
            Message::BenchmarkTitle {
                build_id: BUILD.into(),
            },
            Message::BenchmarkDisplayChanged { changed: false },
        ];
        for event in std::mem::take(&mut evidence.events) {
            messages.push(match event.kind {
                EventKind::Flush { lost_events, .. } => Message::BenchmarkFlush {
                    seq: event.seq,
                    at_ns: event.at_ns,
                    lost_events,
                    no_present_progress,
                },
                EventKind::Resources { .. } => {
                    let (psi, vram, gtt) = if event.at_ns.0 == MEASURED_START {
                        (2.0, 60.0, 40.0)
                    } else {
                        (50.0, 100.0, 100.0)
                    };
                    Message::BenchmarkMemory {
                        event,
                        psi: Some(psi),
                        vram: Some(vram),
                        gtt: Some(Gtt::Measured { percent: gtt }),
                    }
                }
                _ => Message::BenchmarkEvent { event },
            });
        }
        evidence.checks = RunChecks {
            instruments_off: Some(true),
            ..RunChecks::default()
        };
        messages
    }

    #[test]
    fn the_display_the_title_reported_replaces_the_requested_extents_in_its_evidence() {
        let cases = [
            ("fsr4 applied", "fsr4:quality", true),
            ("the title's own upscaler", "title", false),
        ];
        for (case, want, boot_fg) in cases {
            let mut evidence = complete_run(&[16]);
            evidence.provenance.output_extent_px = Some([1920, 1080]);
            evidence.provenance.render_extent_px = Some([1280, 720]);
            evidence.provenance.upscaler = Some("ultra_quality".into());
            evidence.provenance.frame_generation = Some(true);
            let mut messages = simulated_flight(&mut evidence, false);
            messages.push(Message::BenchmarkDisplay {
                output: [2560, 1440],
                render: [1706, 960],
                upscaler: want.to_owned(),
                frame_generation: boot_fg,
            });
            if boot_fg {
                messages.push(Message::BenchmarkFrameGeneration { active: false });
            }

            let status = collect(
                &mut evidence,
                Some(Ran {
                    exit: Exit::Code(0),
                    said: messages,
                    stop: None,
                    transport_errors: 0,
                }),
                false,
                5_000_000_000,
                Some(0),
                BUILD,
            );

            assert_eq!(status, Status::Completed, "case {case}");
            assert_eq!(
                evidence.provenance.output_extent_px,
                Some([2560, 1440]),
                "case {case}"
            );
            assert_eq!(
                evidence.provenance.render_extent_px,
                Some([1706, 960]),
                "case {case}"
            );
            assert_eq!(evidence.provenance.upscaler.as_deref(), Some(want), "case {case}");
            assert_eq!(
                evidence.provenance.frame_generation,
                Some(false),
                "case {case}"
            );
        }
    }

    #[test]
    fn benchmark_child_outcomes_and_evidence_survive_supervision() {
        let cases = [
            ("success", Status::Completed),
            ("cancel", Status::Cancelled),
            ("timeout", Status::TimedOut),
            ("warmup", Status::WarmupTimeout),
            ("warmup_exit", Status::WarmupIncomplete),
            ("crash", Status::TitleFailed),
            ("no_gameplay", Status::NoGameplay),
            ("no_new_presents", Status::NoPresentProgress),
            ("missing_flush", Status::IncompleteEvidence),
            ("missing_resources", Status::IncompleteEvidence),
            ("other_build", Status::Completed),
        ];
        for (case, expected) in cases {
            let mut evidence = complete_run(if case == "no_new_presents" {
                &[]
            } else {
                &[16]
            });
            let mut messages = simulated_flight(&mut evidence, case == "no_new_presents");
            let action = match case {
                "cancel" | "timeout" => {
                    let before_present = messages
                        .iter()
                        .position(|message| {
                            matches!(
                                message,
                                Message::BenchmarkEvent {
                                    event: Event {
                                        kind: EventKind::SegmentStarted {
                                            segment: Segment::Measured
                                        },
                                        ..
                                    }
                                }
                            )
                        })
                        .unwrap();
                    messages.truncate(before_present + 1);
                    "exec /bin/sleep 30\n"
                }
                "warmup" | "warmup_exit" => {
                    messages.truncate(4);
                    if case == "warmup" {
                        "exec /bin/sleep 30\n"
                    } else {
                        "exit 0\n"
                    }
                }
                "no_gameplay" => {
                    messages.clear();
                    "exit 0\n"
                }
                "crash" => "kill -KILL $$\n",
                "missing_flush" => {
                    messages.pop();
                    "exit 0\n"
                }
                "missing_resources" => {
                    messages.retain(|message| !matches!(message, Message::BenchmarkMemory { event, .. } if event.at_ns.0 == MEASURED_START));
                    "exit 0\n"
                }
                _ => "exit 0\n",
            };
            let phase = Mutex::new(None);
            let heard = |message: &Message, _: u64| {
                if let Message::BenchmarkEvent {
                    event:
                        Event {
                            kind: EventKind::SegmentStarted { segment },
                            ..
                        },
                } = message
                {
                    *phase.lock().unwrap() = Some(*segment);
                }
            };
            let stop = || {
                let phase = *phase.lock().unwrap();
                let elapsed = if phase.is_some() && matches!(case, "timeout" | "warmup") {
                    Duration::from_secs(60)
                } else {
                    Duration::ZERO
                };
                deadline(
                    case == "cancel" && phase == Some(Segment::Measured),
                    elapsed,
                    elapsed,
                    phase,
                    10,
                    60,
                )
            };
            let ran = fake_child(
                &messages,
                action,
                Supervision {
                    heard: &heard,
                    stop: &stop,
                },
            );
            let certified_build = if case == "other_build" {
                "different"
            } else {
                BUILD
            };
            let status = collect(
                &mut evidence,
                Some(ran),
                false,
                5_000_000_000,
                Some(0),
                certified_build,
            );
            let (report, status) = report(evidence, status).unwrap();
            assert_eq!(status, expected, "{case}");
            assert_eq!(report.verdict == Verdict::Yes, case == "success", "{case}");
            if case == "other_build" {
                assert_eq!(
                    report.verdict,
                    Verdict::No {
                        reasons: vec![super::super::Reason::Uncertified]
                    }
                );
            }
            let has_intervals = matches!(
                case,
                "success" | "crash" | "missing_flush" | "missing_resources" | "other_build"
            );
            assert_eq!(report.statistics.is_some(), has_intervals, "{case}");
            assert!(
                matches!(
                    report.evidence.events.last().map(|event| &event.kind),
                    Some(EventKind::Flush { .. })
                ),
                "{case}"
            );
            if case == "success" {
                assert_eq!(report.evidence.checks.peak_psi_some_avg10, Some(2.0));
                assert_eq!(report.evidence.checks.peak_vram_percent, Some(60.0));
                assert_eq!(
                    report.evidence.checks.peak_gtt,
                    Some(Gtt::Measured { percent: 40.0 })
                );
            }
        }
    }

    #[test]
    fn a_stopped_run_records_whether_the_terminal_flush_completed() {
        let cases = [
            (
                "the title failed after a complete flush",
                true,
                Verdict::No {
                    reasons: vec![Reason::TitleFailed],
                },
            ),
            (
                "the title stopped before the terminal flush",
                false,
                Verdict::No {
                    reasons: vec![Reason::TitleFailed, Reason::IncompleteFlush],
                },
            ),
        ];
        for (case, flushed, expected) in cases {
            let mut evidence = complete_run(&[16]);
            let mut messages = simulated_flight(&mut evidence, false);
            if !flushed {
                messages.retain(|message| !matches!(message, Message::BenchmarkFlush { .. }));
            }
            let status = collect(
                &mut evidence,
                Some(Ran {
                    exit: Exit::Code(1),
                    said: messages,
                    stop: None,
                    transport_errors: 0,
                }),
                false,
                5_000_000_000,
                Some(0),
                BUILD,
            );
            let (report, status) = report(evidence, status).unwrap();

            assert_eq!(status, Status::TitleFailed, "{case}");
            assert_eq!(report.verdict, expected, "{case}");
        }
    }

    #[test]
    fn a_display_change_the_title_reports_at_run_start_disqualifies_the_run() {
        for (changed, want) in [(false, Verdict::Yes), (true, Verdict::No { reasons: vec![Reason::DisplayChanged] })] {
            let mut evidence = complete_run(&[16]);
            let mut messages = simulated_flight(&mut evidence, false);
            for message in &mut messages {
                if let Message::BenchmarkDisplayChanged { changed: said } = message {
                    *said = changed;
                }
            }
            let ran = Ran { exit: Exit::Code(0), said: messages, stop: None, transport_errors: 0 };
            let status = collect(&mut evidence, Some(ran), false, 5_000_000_000, Some(0), BUILD);
            let (report, _) = report(evidence, status).unwrap();
            assert_eq!(report.verdict, want, "changed={changed}");
        }
    }

    #[test]
    fn benchmark_export_uses_only_the_requested_record() {
        let directory = tempfile::tempdir().unwrap();
        let logs = directory.path();
        let first = new_run_id().unwrap();
        let second = new_run_id().unwrap();
        for id in [&first, &second] {
            let mut evidence = complete_run(&[16]);
            evidence.run_id = id.clone();
            evidence.launch_snapshot = Some(provenance::sanitize_snapshot(id.clone(), [], []));
            let (report, _) = report(evidence, Status::Completed).unwrap();
            export::write(&report, &record_path(logs, &id.0).unwrap()).unwrap();
        }
        let destination = logs.join("shared.json");
        export_record(logs, &first.0, &destination).unwrap();
        let shared: Report = serde_json::from_reader(File::open(&destination).unwrap()).unwrap();
        assert_eq!(shared.evidence.run_id, first);
        assert!(export_record(logs, "../last", &destination).is_err());
        fs::copy(
            record_path(logs, &second.0).unwrap(),
            record_path(logs, &first.0).unwrap(),
        )
        .unwrap();
        assert!(export_record(logs, &first.0, &destination).is_err());
        assert_eq!(
            serde_json::from_reader::<_, Report>(File::open(destination).unwrap())
                .unwrap()
                .evidence
                .run_id,
            first
        );
    }

    #[test]
    fn benchmark_holds_the_shared_run_lock_until_after_the_child_drains() {
        let state = tempfile::tempdir().unwrap();
        let lock = take_run_lock(state.path(), "pengvin benchmark", None).unwrap();
        let refused = AtomicBool::new(false);
        let heard = |message: &Message, _: u64| {
            if !matches!(message, Message::Started) {
                return;
            }
            refused.store(
                matches!(
                    take_run_lock(state.path(), "pengvin run", None),
                    Err(Failure::Locked(_))
                ),
                Ordering::Release,
            );
        };
        let stop = || refused.load(Ordering::Acquire).then_some(Stop::Cancelled);
        let ran = fake_child(
            &[],
            r#"sigblk=$(awk '$1 == "SigBlk:" { print $2 }' /proc/self/status)
printf '{"message":"failed","why":"SigBlk=%s"}\n' "$sigblk" >"/proc/self/fd/$5"
trap 'printf "%s\n" "{\"message\":\"checkpoint\"}" >"/proc/self/fd/$5"; exit 0' TERM
printf '%s\n' '{"message":"started"}' >"/proc/self/fd/$5"
/bin/sleep 30 &
wait
"#,
            Supervision {
                heard: &heard,
                stop: &stop,
            },
        );
        assert_eq!(ran.stop, Some(Stop::Cancelled));
        assert!(ran.said.contains(&Message::Checkpoint), "{:?}", ran.said);
        drop(lock);
        assert!(take_run_lock(state.path(), "pengvin benchmark", None).is_ok());
    }
}
