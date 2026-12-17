use std::fs::{self, File};
use std::io::Write;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pengvin_core::bench_stats::ShaderObjectCache;
use pengvin_core::paths::{self, Place};
use pengvin_loader::script_hook::builtin_benchmark_route_hash;
use serde::{Deserialize, Serialize};

use crate::benchmark::{
    Clock, EventKind, Evidence, Reason, Report, Requirements, RouteHash, RouteQualification,
    RunChecks, RunId, RunOutcome, SCHEMA_VERSION, Segment, Statistics, Verdict, cli, export,
    provenance, stats, validity,
};

use super::TitleHandoff;
use super::channel::Message;
use super::child::{self, Exit, Ran, Stop};
use super::clock;
use super::failure::{At, Failure};
use super::lock::{self, Holder, Lock};
use super::plan::{Note, Plan};
use super::report::{Event, Phase, Reporter, Stage};
use super::rest;
use super::spec::{self, Spec};
use crate::settings::{self, Flag, Resolved};

pub struct Asked {
    pub file: Option<PathBuf>,
    pub profile: Option<String>,
    pub flags: Vec<Flag>,
}

impl Asked {
    pub fn resolve(&self) -> Result<Resolved, Failure> {
        settings::resolve(self.file.as_deref(), self.profile.as_deref(), &self.flags)
    }
}

pub struct Session {
    pub resolved: Resolved,
    pub plan: Plan,
    _lock: Lock,
    _watch: child::Watch,
}

impl Session {
    pub fn open(asked: &Asked, command: &str, reporter: Option<&Reporter>) -> Result<Self, Vec<Failure>> {
        let mut resolved = asked.resolve().map_err(|failure| vec![failure])?;
        let mut plan = Plan::new(&mut resolved)?;
        let lock = take_run_lock(
            &pengvin_core::paths::state_home(),
            command,
            resolved.profile.as_deref(),
        )
        .map_err(|failure| vec![failure])?;
        // Under the lock, so no running title's menu writes config.toml at the same time. An ini that cannot be
        // read stops the run, as a later menu save would replace it unread; a config.toml or saves folder that
        // cannot be written only leaves the move to the next run.
        if let Some(planned) = crate::pengvin_menu::config::ini_move(&resolved).map_err(|failure| vec![failure])? {
            let ini = planned.ini.clone();
            let note = match crate::pengvin_menu::config::apply_ini_move(&resolved.file, planned) {
                Ok(made) => made.note(),
                // The failure may come after config.toml got some keys; the ini keeps them all either way.
                Err(failure) => format!(
                    "{}: moving its display settings into config.toml did not finish ({}); this run uses config.toml as it is, the ini keeps them, and the next run tries again",
                    ini.display(),
                    failure.message()
                ),
            };
            resolved = asked.resolve().map_err(|failure| vec![failure])?;
            plan = Plan::new(&mut resolved)?;
            plan.notes.push(Note::Settings(note));
        }
        let watch = child::watch();
        if let Some(reporter) = reporter {
            let pending: Vec<_> = plan.notes.iter().filter_map(|note| match note {
                Note::Graphics(step, _) => Some(*step),
                _ => None,
            }).collect();
            if !pending.is_empty() {
                crate::setup::install(&resolved, &pending, command, reporter).map_err(|failure| vec![failure])?;
                plan.notes.retain(|note| !matches!(note, Note::Graphics(..)));
            }
        }
        rest::stop();
        let paths = &plan.settings.paths;
        for dir in [
            paths.saves.to_path_buf(),
            paths.cache.to_path_buf(),
            paths.logs.to_path_buf(),
            plan.driver.cache(&plan.settings),
        ] {
            std::fs::create_dir_all(&dir)
                .at(dir.display())
                .map_err(|failure| vec![failure])?;
        }
        Ok(Self {
            resolved,
            plan,
            _lock: lock,
            _watch: watch,
        })
    }
}

pub(crate) fn take_run_lock(
    state: &Path,
    command: &str,
    profile: Option<&str>,
) -> Result<Lock, Failure> {
    let holder = Holder {
        pid: std::process::id(),
        command: command.to_owned(),
        profile: profile.map(str::to_owned),
        started: clock::iso(clock::now()),
    };
    lock::acquire(&state.join("run.lock"), &holder, "run")
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResultsPresentation {
    /// Show the full-screen results and wait for the player.
    #[default]
    Screen,
    /// Save the export and end the title without showing the results.
    Silent,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct TitleBenchmark {
    pub origin_ns: u64,
    pub ack_fd: RawFd,
    pub presentation: ResultsPresentation,
    pub interactive: bool,
}

pub(crate) const OFFLINE_ROUTE_REPORT: &[u8] =
    include_bytes!("../../../../contract/benchmark-route-report.json");

pub(crate) fn offline_report_digest() -> String {
    blake3::hash(OFFLINE_ROUTE_REPORT).to_hex().to_string()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Certificate {
    schema_version: u32,
    route_hash: RouteHash,
    title_build_id: String,
    offline_report_digest: String,
    live_flight: LiveFlight,
    clearance: Clearance,
    clipping_timing_impact: ClippingTimingImpact,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveFlight {
    run_id: String,
    export_digest: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Clearance {
    NotProven,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClippingTimingImpact {
    Unproven,
}

impl Certificate {
    pub(crate) fn installed(reporter: &Reporter) -> Option<Self> {
        match Self::read(&paths::data_home().join("benchmark-route.json")) {
            Ok(certificate) => certificate,
            Err(failure) => {
                reporter.note(failure.message());
                None
            }
        }
    }

    fn read(path: &Path) -> Result<Option<Self>, Failure> {
        let file = match File::open(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            other => other.at(path.display())?,
        };
        let certificate: Self = serde_json::from_reader(file)
            .map_err(|error| Failure::Config(format!("{}: {error}", path.display())))?;
        if certificate.schema_version != 2
            || certificate.route_hash.0 != builtin_benchmark_route_hash()
            || certificate.offline_report_digest != offline_report_digest()
            || !valid_title_build_id(&certificate.title_build_id)
            || !valid_run_id(&certificate.live_flight.run_id)
            || !hex(&certificate.live_flight.export_digest, 64)
        {
            return Err(Failure::Config(format!(
                "invalid benchmark route certificate: {}",
                path.display()
            )));
        }
        Ok(Some(certificate))
    }

    pub(crate) fn certify(data_home: &Path, run_id: &str, build: &str) -> Result<(), Failure> {
        let certificate = Self::from_export(data_home, run_id, build, false)?;
        let path = data_home.join("benchmark-route.json");
        pengvin_core::policy::ensure_outside_repo(&path).map_err(cli::tool_failure)?;
        write_atomic_json(&path, &certificate)
    }

    fn from_export(data_home: &Path, run_id: &str, build: &str, automatic: bool) -> Result<Self, Failure> {
        let invalid = |why: &str| Failure::Config(format!("cannot certify {run_id}: {why}"));
        if !valid_run_id(run_id) {
            return Err(invalid("invalid benchmark run ID"));
        }
        if !valid_title_build_id(build) {
            return Err(invalid("invalid title build identity"));
        }
        let export = data_home.join("benchmarks").join(format!("{run_id}.json"));
        let bytes = fs::read(&export).at(export.display())?;
        let report: Report = serde_json::from_slice(&bytes).map_err(cli::tool_failure)?;
        if report.schema_version != SCHEMA_VERSION || report.evidence.run_id.0 != run_id {
            return Err(invalid("export schema or run ID does not match"));
        }
        let route_hash = RouteHash(builtin_benchmark_route_hash());
        validity::check_live_flight(&report.evidence, &route_hash, build)
            .map_err(|why| invalid(&why))?;
        if automatic {
            let expected = Verdict::No { reasons: vec![Reason::Uncertified] };
            if report.verdict != expected || validity::evaluate(&report.evidence).map_err(cli::tool_failure)? != expected {
                return Err(invalid("the route must be the only missing qualification"));
            }
        }
        let certificate = Self {
            schema_version: 2,
            route_hash,
            title_build_id: build.to_owned(),
            offline_report_digest: offline_report_digest(),
            live_flight: LiveFlight {
                run_id: run_id.to_owned(),
                export_digest: blake3::hash(&bytes).to_hex().to_string(),
            },
            clearance: Clearance::NotProven,
            clipping_timing_impact: ClippingTimingImpact::Unproven,
        };
        Ok(certificate)
    }

    fn previous(build: &str, reporter: &Reporter) -> Option<Self> {
        let home = paths::data_home();
        let mut reports: Vec<_> = fs::read_dir(home.join("benchmarks")).ok()?.flatten().filter_map(|entry| {
            let path = entry.path();
            let id = path.file_stem()?.to_str()?;
            if path.extension()? != "json" || !valid_run_id(id) || !entry.file_type().ok()?.is_file() { return None; }
            Some((entry.metadata().ok()?.modified().ok()?, id.to_owned()))
        }).collect();
        reports.sort_unstable_by(|a, b| b.cmp(a));
        for (_, id) in reports {
            if super::child::stopped() { return None; }
            if let Ok(certificate) = Self::from_export(&home, &id, build, true) {
                let path = home.join("benchmark-route.json");
                if let Err(error) = pengvin_core::policy::ensure_outside_repo(&path).map_err(cli::tool_failure)
                    .and_then(|_| write_atomic_json(&path, &certificate))
                {
                    reporter.note(error.message());
                }
                reporter.note(&format!("Benchmark route verified with run {id}."));
                return Some(certificate);
            }
        }
        None
    }
}

fn valid_title_build_id(build: &str) -> bool {
    let mut parts = build.splitn(4, '-');
    parts.next() == Some("pe")
        && parts.next().is_some_and(|part| hex(part, 8))
        && parts.next().is_some_and(|part| hex(part, 8))
        && parts.next().is_some_and(|key| {
            key == "no-codeview"
                || !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

fn hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn valid_run_id(run_id: &str) -> bool {
    let Some((session_id, index)) = run_id.split_once('-') else {
        return false;
    };
    hex(session_id, 32)
        && index
            .parse::<u64>()
            .is_ok_and(|value| value != 0 && value.to_string() == index)
}

pub(crate) fn export_directory() -> PathBuf {
    paths::data_home().join("benchmarks")
}

#[derive(Clone, Copy)]
pub(crate) enum RouteSelection<'a> {
    BuiltIn(Option<&'a Certificate>),
    Manual(&'a Path),
}

impl RouteSelection<'_> {
    fn requirements(self) -> Requirements {
        let qualification = match self {
            Self::BuiltIn(Some(cert)) => RouteQualification::OfflineCertified {
                offline_report_digest: cert.offline_report_digest.clone(),
            },
            Self::BuiltIn(None) => RouteQualification::Uncertified,
            Self::Manual(_) => RouteQualification::Manual,
        };
        Requirements {
            route_hash: RouteHash(builtin_benchmark_route_hash()),
            qualification,
        }
    }
}

#[derive(Serialize)]
struct SessionFile {
    session_id: String,
    certified_route_hash: String,
    certified_build_id: String,
    route_path: PathBuf,
    system: crate::benchmark::Provenance,
    settings: provenance::LaunchSnapshot,
    runs: Vec<SessionRun>,
}

#[derive(Serialize)]
struct SessionRun {
    run_id: String,
    state: SaveState,
    path: Option<PathBuf>,
    provisional_verdict: Option<Verdict>,
    final_verdict: Option<Verdict>,
    summary: Option<Statistics>,
    shader_object_cache: Option<ShaderObjectCache>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum SaveState {
    Saving,
    Saved,
    Failed,
}

struct Attempt {
    epoch: u64,
    launch: bool,
    messages: Vec<Message>,
}

struct HostState {
    file: SessionFile,
    attempt: Option<Attempt>,
    title: Option<String>,
    gpu: Option<String>,
    display: Option<DisplayReport>,
    /// Whether frame generation was running, reported after the swapchain decided.
    frame_generation: Option<bool>,
    startup_cache: Option<ShaderObjectCache>,
    device_lost: bool,
    protocol_errors: u64,
    transport_baseline: u64,
    exit_code: Option<u8>,
}

/// The display values the title reported applying, which decide this run's provenance.
#[derive(Clone, PartialEq, Eq)]
struct DisplayReport {
    output: [u32; 2],
    render: [u32; 2],
    upscaler: String,
    frame_generation: bool,
}

impl DisplayReport {
    fn of(
        output: [u32; 2],
        render: [u32; 2],
        upscaler: String,
        frame_generation: bool,
    ) -> Self {
        Self {
            output,
            render,
            upscaler,
            frame_generation,
        }
    }

    fn message(&self) -> Message {
        Message::BenchmarkDisplay {
            output: self.output,
            render: self.render,
            upscaler: self.upscaler.clone(),
            frame_generation: self.frame_generation,
        }
    }
}

impl HostState {
    fn qualify_next_flight(&mut self, directory: &Path) {
        if !self.file.route_path.as_os_str().is_empty() || !self.file.certified_build_id.is_empty() {
            return;
        }
        let Some(run) = self.file.runs.last() else { return };
        let Some(Verdict::No { reasons }) = &run.final_verdict else { return };
        if !matches!(run.state, SaveState::Saved) || reasons.as_slice() != [Reason::Uncertified] {
            return;
        }
        let Some(build) = self.title.as_deref() else { return };
        if self.file.system.title_build_id.as_deref() == Some(build)
            && let Some(home) = directory.parent()
            && directory == home.join("benchmarks")
            && let Ok(cert) = Certificate::from_export(home, &run.run_id, build, true)
        {
            self.file.certified_route_hash = cert.route_hash.0;
            self.file.certified_build_id = cert.title_build_id;
        }
    }

    fn push(&mut self, message: &Message) {
        self.attempt
            .as_mut()
            .expect("active benchmark attempt")
            .messages
            .push(message.clone());
    }
}

type EvidenceFactory<'a> = dyn Fn(RunId) -> Evidence + Send + Sync + 'a;

struct BenchmarkLink {
    path: PathBuf,
    origin_ns: u64,
    ack: UnixStream,
    child_ack: UnixStream,
}

impl BenchmarkLink {
    fn open(path: PathBuf) -> Result<Self, Failure> {
        let (ack, child_ack) = UnixStream::pair().at("benchmark acknowledgement socket")?;
        Ok(Self {
            path,
            origin_ns: cli::now_ns(),
            ack,
            child_ack,
        })
    }

    fn wire(&self, title: &mut Spec<TitleHandoff>, presentation: ResultsPresentation, interactive: bool) {
        let ack_fd = self.child_ack.as_raw_fd();
        title.inherit.push(ack_fd);
        title.handoff.benchmark = Some(TitleBenchmark {
            origin_ns: self.origin_ns,
            ack_fd,
            presentation,
            interactive,
        });
        title.handoff.settings.dev.script.benchmark_session = Some(Place::new(&self.path));
    }

    fn reply(&self, key: &str, reply: &str) -> std::io::Result<()> {
        writeln!(&self.ack, "{key} {reply}")
    }
}

pub(crate) struct InteractiveBenchmark<'a> {
    session: &'a Session,
    link: Arc<BenchmarkLink>,
    reporter: &'a Reporter,
    state: Mutex<InteractiveState<'a>>,
}

#[derive(Default)]
struct InteractiveState<'a> {
    host: Option<BenchmarkHost<'a>>,
    title: Option<String>,
    gpu: Option<provenance::DeviceReport>,
    display: Option<DisplayReport>,
    frame_generation: Option<bool>,
}

impl InteractiveBenchmark<'_> {
    pub(crate) fn wire(&self, title: &mut Spec<TitleHandoff>) {
        self.link.wire(title, ResultsPresentation::Screen, true);
    }

    pub(crate) fn heard(&self, message: &Message, lost: u64) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(host) = &state.host {
            host.heard(message, lost);
            return;
        }
        match message {
            Message::BenchmarkTitle { build_id } => state.title = Some(build_id.clone()),
            Message::BenchmarkGpu { vendor, device, name } => {
                state.gpu = Some(provenance::DeviceReport {
                    vendor: *vendor,
                    device: *device,
                    name: name.clone(),
                });
            }
            Message::BenchmarkDisplay {
                output,
                render,
                upscaler,
                frame_generation,
            } => {
                state.display = Some(DisplayReport::of(
                    *output,
                    *render,
                    upscaler.clone(),
                    *frame_generation,
                ))
            }
            Message::BenchmarkFrameGeneration { active } => {
                state.frame_generation = Some(*active)
            }
            Message::BenchmarkPrepare { request } => {
                let certificate = Certificate::installed(self.reporter);
                let result = cli::new_run_id().and_then(|id| {
                    self.session.arm_link(
                        id.0,
                        RouteSelection::BuiltIn(certificate.as_ref()),
                        None,
                        self.reporter,
                        Arc::clone(&self.link),
                    )
                });
                let reply = match result {
                    Ok(host) => {
                        host.state().title = state.title.take();
                        if let Some(gpu) = state.gpu.take() {
                            host.heard(
                                &Message::BenchmarkGpu {
                                    vendor: gpu.vendor,
                                    device: gpu.device,
                                    name: gpu.name,
                                },
                                0,
                            );
                        }
                        if let Some(display) = state.display.take() {
                            host.heard(&display.message(), 0);
                        }
                        if let Some(active) = state.frame_generation {
                            host.heard(&Message::BenchmarkFrameGeneration { active }, 0);
                        }
                        state.host = Some(host);
                        "ready"
                    }
                    Err(failure) => {
                        self.reporter.note(failure.message());
                        "failed"
                    }
                };
                if let Err(error) = self.link.reply(&format!("prepare-{request}"), reply) {
                    self.reporter.note(&format!("benchmark preparation acknowledgement: {error}"));
                }
            }
            _ => {}
        }
    }

    pub(crate) fn finish(self, result: &Result<Option<Ran>, Failure>) {
        let state = self.state.into_inner().unwrap_or_else(|error| error.into_inner());
        if let Some(host) = state.host {
            host.finish(result, false, None);
        }
    }
}

pub(crate) struct BenchmarkHost<'a> {
    link: Arc<BenchmarkLink>,
    directory: PathBuf,
    destination: Option<&'a Path>,
    reporter: &'a Reporter,
    evidence: Box<EvidenceFactory<'a>>,
    journal: Option<cli::Journal>,
    presentation: ResultsPresentation,
    clock: Mutex<HostClock>,
    state: Mutex<HostState>,
}

/// Time since the current attempt began, falling back to the launch origin
/// before any restart has been recorded.
fn attempt_elapsed(origin_ns: u64, now_ns: u64, restart_ns: Option<u64>) -> Duration {
    Duration::from_nanos(now_ns.saturating_sub(restart_ns.unwrap_or(origin_ns)))
}

/// The phase and the attempt clocks, read together so a poll cannot see a cleared phase with a
/// stale attempt clock and call a fresh attempt a startup timeout.
pub(crate) struct HostClock {
    phase: Option<Segment>,
    /// Whether an attempt is timed. A fresh clock is armed so a title that hangs at boot, loading
    /// or shader compile still hits the startup window before its first flight; completing an
    /// attempt disarms it, and the next attempt arms it again.
    armed: bool,
    /// When the current attempt started. Set on every `BenchmarkStarted`.
    attempt_started: Option<u64>,
    /// When a restart started; the first attempt keeps the launch origin for its startup window.
    restart_started: Option<u64>,
}

impl Default for HostClock {
    fn default() -> Self {
        Self {
            phase: None,
            armed: true,
            attempt_started: None,
            restart_started: None,
        }
    }
}

/// What the stop poll reads from one `HostClock` snapshot.
pub(crate) struct StopTimes {
    pub(crate) phase: Option<Segment>,
    pub(crate) startup: Duration,
    pub(crate) attempt: Duration,
}

impl HostClock {
    /// Starts an attempt: stamp its clock before clearing the phase, in one critical section.
    fn begin_attempt(&mut self, now_ns: u64, first: bool) {
        self.armed = true;
        self.attempt_started = Some(now_ns);
        if !first {
            self.restart_started = Some(now_ns);
        }
        self.phase = None;
    }

    /// Stops timing: a completed attempt must not fire a deadline on the results screen.
    fn disarm(&mut self) {
        self.armed = false;
    }

    pub(crate) fn stop_times(&self, origin_ns: u64, now_ns: u64) -> StopTimes {
        if !self.armed {
            return StopTimes {
                phase: None,
                startup: Duration::ZERO,
                attempt: Duration::ZERO,
            };
        }
        StopTimes {
            phase: self.phase,
            startup: attempt_elapsed(origin_ns, now_ns, self.restart_started),
            attempt: attempt_elapsed(origin_ns, now_ns, self.attempt_started),
        }
    }
}

impl Session {
    fn benchmark_path(&self) -> PathBuf {
        self.plan
            .settings
            .dev
            .script
            .benchmark_session
            .as_deref()
            .map_or_else(
                || paths::state_home().join("benchmark-session.json"),
                Path::to_owned,
            )
    }

    pub(crate) fn interactive_benchmark<'a>(&'a self, reporter: &'a Reporter) -> Result<InteractiveBenchmark<'a>, Failure> {
        Ok(InteractiveBenchmark {
            session: self,
            link: Arc::new(BenchmarkLink::open(self.benchmark_path())?),
            reporter,
            state: Mutex::default(),
        })
    }

    pub(crate) fn arm<'a>(
        &'a self,
        session_id: String,
        route: RouteSelection<'_>,
        destination: Option<&'a Path>,
        reporter: &'a Reporter,
    ) -> Result<BenchmarkHost<'a>, Failure> {
        let link = Arc::new(BenchmarkLink::open(self.benchmark_path())?);
        self.arm_link(session_id, route, destination, reporter, link)
    }

    fn arm_link<'a>(
        &'a self,
        session_id: String,
        route: RouteSelection<'_>,
        destination: Option<&'a Path>,
        reporter: &'a Reporter,
        link: Arc<BenchmarkLink>,
    ) -> Result<BenchmarkHost<'a>, Failure> {
        pengvin_core::policy::ensure_outside_repo(&link.path).map_err(cli::tool_failure)?;
        let system = provenance::collect(&self.resolved).map_err(cli::tool_failure)?;
        let previous;
        let route = match (route, system.title_build_id.as_deref()) {
            (RouteSelection::BuiltIn(installed), Some(build)) if !installed.is_some_and(|cert| cert.title_build_id == build) => {
                previous = Certificate::previous(build, reporter);
                if previous.is_none() {
                    reporter.note("The first clean flight verifies the route for subsequent runs.");
                }
                RouteSelection::BuiltIn(previous.as_ref())
            }
            _ => route,
        };
        let env = self.plan.title_env();
        let snapshot =
            move |id| provenance::snapshot(id, &self.resolved, &env, spec::driver_variable);
        let requirements = route.requirements();
        let instruments_off = cli::instruments_off(&self.plan.settings);
        let evidence = move |run_id: RunId| Evidence {
            launch_snapshot: Some(snapshot(run_id.clone())),
            run_id,
            route_hash: None,
            clock: Clock::Monotonic,
            provenance: system.clone(),
            checks: RunChecks {
                instruments_off: Some(instruments_off),
                ..RunChecks::default()
            },
            requirements: requirements.clone(),
            events: Vec::new(),
        };
        BenchmarkHost::open(
            session_id,
            link,
            export_directory(),
            route,
            destination,
            reporter,
            Box::new(evidence),
            cli::Journal::open(),
        )
    }
}

impl<'a> BenchmarkHost<'a> {
    fn open(
        session_id: String,
        link: Arc<BenchmarkLink>,
        directory: PathBuf,
        route: RouteSelection<'_>,
        destination: Option<&'a Path>,
        reporter: &'a Reporter,
        evidence: Box<EvidenceFactory<'a>>,
        journal: Option<cli::Journal>,
    ) -> Result<Self, Failure> {
        let seed = evidence(RunId(session_id.clone()));
        let (certificate, route_path) = match route {
            RouteSelection::BuiltIn(certificate) => (certificate, PathBuf::new()),
            RouteSelection::Manual(path) => (None, path.to_owned()),
        };
        let file = SessionFile {
            session_id,
            certified_route_hash: certificate
                .map(|cert| cert.route_hash.0.clone())
                .unwrap_or_default(),
            certified_build_id: certificate
                .map(|cert| cert.title_build_id.clone())
                .unwrap_or_default(),
            route_path,
            system: seed.provenance,
            settings: seed.launch_snapshot.expect("benchmark launch snapshot"),
            runs: Vec::new(),
        };
        write_atomic_json(&link.path, &file)?;
        Ok(Self {
            link,
            directory,
            destination,
            reporter,
            evidence,
            journal,
            presentation: ResultsPresentation::default(),
            clock: Mutex::default(),
            state: Mutex::new(HostState {
                file,
                attempt: None,
                title: None,
                gpu: None,
                display: None,
                frame_generation: None,
                startup_cache: None,
                device_lost: false,
                protocol_errors: 0,
                transport_baseline: 0,
                exit_code: None,
            }),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HostState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn set_presentation(&mut self, presentation: ResultsPresentation) {
        self.presentation = presentation;
    }

    pub(crate) fn wire(&self, title: &mut Spec<TitleHandoff>) {
        self.link.wire(title, self.presentation, false);
    }

    #[cfg(test)]
    fn id(&self) -> String {
        self.state().file.session_id.clone()
    }

    fn clock(&self) -> std::sync::MutexGuard<'_, HostClock> {
        self.clock.lock().unwrap_or_else(|error| error.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn phase(&self) -> Option<Segment> {
        self.clock().phase
    }

    pub(crate) fn stop_times(&self, origin_ns: u64, now_ns: u64) -> StopTimes {
        self.clock().stop_times(origin_ns, now_ns)
    }

    fn set_phase(&self, phase: Option<Segment>) {
        self.clock().phase = phase;
    }

    pub(crate) fn heard(&self, message: &Message, transport_errors: u64) {
        let mut state = self.state();
        let (run_id, payload) = match message {
            Message::BenchmarkPrepare { request } => {
                self.reply(&mut state, &format!("prepare-{request}"), "ready");
                return;
            }
            Message::BenchmarkTitle { build_id } => {
                if state.title.replace(build_id.clone()).is_some() {
                    state.protocol_errors += 1;
                }
                return;
            }
            Message::BenchmarkGpu { vendor, device, name } => {
                let report = provenance::DeviceReport {
                    vendor: *vendor,
                    device: *device,
                    name: name.clone(),
                };
                let gpu = provenance::reported_gpu(&report);
                if state.gpu.is_some() && state.gpu != gpu {
                    state.protocol_errors += 1;
                }
                if state.gpu != gpu {
                    state.gpu = gpu.clone();
                    state.file.system.gpu = gpu;
                    self.update(&state.file);
                }
                return;
            }
            Message::BenchmarkDisplay {
                output,
                render,
                upscaler,
                frame_generation,
            } => {
                // The results card reads the session file's system rather than the export, so the
                // effective display has to land there too.
                state.file.system.record_display(
                    *output,
                    *render,
                    upscaler.clone(),
                    *frame_generation,
                );
                state.display = Some(DisplayReport::of(
                    *output,
                    *render,
                    upscaler.clone(),
                    *frame_generation,
                ));
                self.update(&state.file);
                return;
            }
            Message::BenchmarkFrameGeneration { active } => {
                // The swapchain decides after boot whether AMD's generation can run at all.
                state.file.system.frame_generation = Some(*active);
                state.frame_generation = Some(*active);
                self.update(&state.file);
                return;
            }
            Message::BenchmarkCacheOpened { cache } => {
                if state.startup_cache.replace(cache.clone()).is_some() {
                    state.protocol_errors += 1;
                }
                if state.attempt.as_ref().is_some_and(|attempt| attempt.launch)
                    && let Some(run) = state.file.runs.last_mut()
                {
                    run.shader_object_cache = Some(cache.clone());
                    self.update(&state.file);
                }
                return;
            }
            Message::DeviceLost { .. } => {
                state.device_lost = true;
                return;
            }
            Message::BenchmarkRun { run_id, payload } => (run_id, payload.as_ref()),
            _ => return,
        };
        if let Message::BenchmarkStarted { epoch, hash, launch, shader_object_cache } = payload {
            if state.attempt.is_some() || *run_id != next_id(&state.file) {
                state.protocol_errors += 1;
                return;
            }
            self.start(&mut state, *epoch, hash.clone(), *launch, shader_object_cache.clone());
            return;
        }
        if matches!(payload, Message::BenchmarkAbandoned) {
            self.abandon(&mut state, run_id, transport_errors);
            return;
        }
        let is_current = state
            .file
            .runs
            .last()
            .is_some_and(|run| run.run_id == *run_id);
        if !is_current || state.attempt.is_none() {
            state.protocol_errors += 1;
            if matches!(payload, Message::BenchmarkFlush { .. }) {
                self.reply(&mut state, run_id, "failed");
            }
            return;
        }
        match payload {
            Message::BenchmarkEvent { event } => {
                let (segment, lifecycle) = match event.kind {
                    EventKind::SegmentStarted { segment } => {
                        self.set_phase(Some(segment));
                        (Some(segment), Stage::Started)
                    }
                    EventKind::SegmentEnded { segment } => (Some(segment), Stage::Finished),
                    _ => (None, Stage::Finished),
                };
                if let Some(segment) = segment {
                    let phase = match segment {
                        Segment::Warmup => Phase::Warmup,
                        Segment::Measured => Phase::Measured,
                        Segment::Cooldown => Phase::Cooldown,
                    };
                    self.reporter.event(Event::Phase {
                        phase,
                        state: lifecycle,
                        code: None,
                    });
                }
                state.push(payload);
            }
            Message::BenchmarkMemory { .. }
            | Message::BenchmarkStartupTimedOut
            | Message::BenchmarkMenu { .. }
            | Message::BenchmarkDisplayChanged { .. } => {
                state.push(payload);
            }
            Message::BenchmarkFlush { at_ns, .. } => {
                state.push(payload);
                self.complete(&mut state, Exit::Code(0), None, at_ns.0, transport_errors);
                self.reply_saved(&mut state, run_id);
            }
            _ => state.protocol_errors += 1,
        }
    }

    fn reply_saved(&self, state: &mut HostState, run_id: &str) {
        let saved = state
            .file
            .runs
            .last()
            .is_some_and(|run| matches!(run.state, SaveState::Saved));
        self.reply(state, run_id, if saved { "saved" } else { "failed" });
    }

    /// Ends a run the title lost before its flush, so the title's next run can start: an attempt in
    /// progress is published from what arrived, and a run whose start never arrived is kept as failed.
    fn abandon(&self, state: &mut HostState, run_id: &str, transport_errors: u64) {
        let current = state.file.runs.last().is_some_and(|run| run.run_id == run_id);
        if state.attempt.is_some() && current {
            let at_ns = cli::now_ns().saturating_sub(self.link.origin_ns);
            self.complete(state, Exit::Code(0), None, at_ns, transport_errors);
            return self.reply_saved(state, run_id);
        }
        if state.attempt.is_none() && run_id == next_id(&state.file) {
            state.file.runs.push(SessionRun {
                run_id: run_id.into(),
                state: SaveState::Failed,
                path: None,
                provisional_verdict: None,
                final_verdict: Some(Verdict::No { reasons: vec![Reason::ExportFailed] }),
                summary: None,
                shader_object_cache: None,
            });
            // The first run's startup window is still timing: the lost run must not end the title on its card,
            // so the clock stops before the session file is written.
            self.clock().disarm();
            state.exit_code = Some(1);
            state.protocol_errors = 0;
            state.transport_baseline = transport_errors;
            self.update(&state.file);
            return self.reply(state, run_id, "failed");
        }
        state.protocol_errors += 1;
        self.reply(state, run_id, "refused");
    }

    fn reply(&self, state: &mut HostState, key: &str, reply: &str) {
        if let Err(error) = self.link.reply(key, reply) {
            self.reporter
                .note(&format!("benchmark acknowledgement: {error}"));
            state.exit_code = Some(1);
        }
    }

    fn start(
        &self,
        state: &mut HostState,
        epoch: u64,
        hash: Option<RouteHash>,
        launch: bool,
        shader_object_cache: Option<ShaderObjectCache>,
    ) {
        state.qualify_next_flight(&self.directory);
        let first = state.file.runs.is_empty();
        let run_id = next_id(&state.file);
        state.file.runs.push(SessionRun {
            run_id: run_id.clone(),
            state: SaveState::Saving,
            path: None,
            provisional_verdict: None,
            final_verdict: None,
            summary: None,
            shader_object_cache: if launch { state.startup_cache.clone() } else { shader_object_cache },
        });
        self.clock().begin_attempt(cli::now_ns(), first);
        state.attempt = Some(Attempt {
            epoch,
            launch,
            messages: hash
                .into_iter()
                .map(|hash| Message::BenchmarkRoute { hash })
                .collect(),
        });
        self.update(&state.file);
        self.reporter
            .event(Event::BenchmarkStarted { run: run_id.clone() });
    }

    pub(crate) fn finish(
        &self,
        result: &Result<Option<Ran>, Failure>,
        launch: bool,
        before_title: Option<cli::Status>,
    ) -> Option<u8> {
        let mut state = self.state();
        let elapsed = cli::now_ns().saturating_sub(self.link.origin_ns);
        let ran = result.as_ref().ok().and_then(Option::as_ref);
        let stop = ran.and_then(|ran| ran.stop);
        let exit = ran.map_or(Exit::Code(1), |ran| ran.exit);
        let lost = ran.map_or(0, |ran| ran.transport_errors);
        if state.attempt.is_none() && state.file.runs.is_empty() && launch {
            self.start(&mut state, elapsed, None, true, None);
        }
        if state.attempt.is_some() {
            if let Some(status) = before_title {
                let run_id = last_id(&state.file);
                let mut evidence = (self.evidence)(RunId(run_id));
                if status == cli::Status::Cancelled {
                    cli::force_end(&mut evidence.events, elapsed, RunOutcome::Interrupted);
                }
                cli::incomplete_flush(&mut evidence.events, elapsed, 0);
                state.attempt = None;
                self.clock().disarm();
                self.publish(&mut state, evidence, status);
            } else {
                self.complete(&mut state, exit, stop, elapsed, lost);
            }
        }
        state.exit_code
    }

    fn complete(
        &self,
        state: &mut HostState,
        exit: Exit,
        stop: Option<Stop>,
        elapsed: u64,
        lost: u64,
    ) {
        let attempt = state.attempt.take().expect("active benchmark attempt");
        self.clock().disarm();
        let run_id = last_id(&state.file);
        let mut evidence = (self.evidence)(RunId(run_id));
        if matches!(evidence.requirements.qualification, RouteQualification::Uncertified)
            && !state.file.certified_build_id.is_empty()
            && state.file.certified_route_hash == evidence.requirements.route_hash.0
        {
            evidence.requirements.qualification = RouteQualification::OfflineCertified {
                offline_report_digest: offline_report_digest(),
            };
        }
        let mut messages = attempt.messages;
        if let Some(build_id) = &state.title {
            messages.push(Message::BenchmarkTitle {
                build_id: build_id.clone(),
            });
        }
        if state.device_lost {
            messages.push(Message::DeviceLost { why: String::new() });
        }
        let faults = self.journal.as_ref().and_then(|journal| {
            journal.faults(
                self.link.origin_ns.saturating_add(attempt.epoch),
                self.link.origin_ns.saturating_add(elapsed),
            )
        });
        let status = cli::collect(
            &mut evidence,
            Some(Ran {
                exit,
                stop,
                said: messages,
                transport_errors: lost
                    .saturating_sub(state.transport_baseline)
                    .saturating_add(state.protocol_errors),
            }),
            child::stopped(),
            elapsed,
            faults,
            &state.file.certified_build_id,
        );
        let measured = stats::measured_window(&evidence);
        for event in &mut evidence.events {
            if let EventKind::FocusRun { losses } = &mut event.kind {
                losses.retain_mut(|loss| {
                    if let Some(clipped) = measured.and_then(|window| loss.clip(window)) {
                        *loss = clipped;
                        true
                    } else {
                        false
                    }
                });
            }
        }
        self.publish(state, evidence, status);
        state.protocol_errors = 0;
        state.transport_baseline = lost;
    }

    fn publish(&self, state: &mut HostState, mut evidence: Evidence, status: cli::Status) {
        let shader_object_cache = state.file.runs.last().and_then(|run| run.shader_object_cache.clone());
        evidence.provenance.record_shader_object_cache(shader_object_cache);
        evidence.provenance.gpu.clone_from(&state.file.system.gpu);
        // Every attempt in this title process runs with the display the title reported at boot,
        // so a Run again flight keeps it too.
        if let Some(display) = &state.display {
            evidence.provenance.record_display(
                display.output,
                display.render,
                display.upscaler.clone(),
                display.frame_generation,
            );
        }
        // The runtime report is the last word on frame generation: it can be turned off after boot.
        if let Some(active) = state.frame_generation {
            evidence.provenance.frame_generation = Some(active);
        }
        let path = self.directory.join(format!("{}.json", evidence.run_id.0));
        let result = cli::report(evidence, status).and_then(|(report, status)| {
            let run = state
                .file
                .runs
                .last_mut()
                .expect("active benchmark metadata");
            run.provisional_verdict = Some(report.verdict.clone());
            run.summary.clone_from(&report.statistics);
            self.update(&state.file);
            fs::create_dir_all(&self.directory).at(self.directory.display())?;
            export::write(&report, &path).map_err(cli::tool_failure)?;
            let mut code = cli::exit_code(status, &report.verdict);
            if let Some(destination) = self.destination
                && let Err(error) = export::write(&report, destination)
            {
                let failure = cli::tool_failure(error);
                code = failure.code();
                self.reporter.refused(&[failure]);
            }
            self.reporter.evidence(&report.evidence.events);
            Ok((report.verdict, status, code))
        });
        let run = state
            .file
            .runs
            .last_mut()
            .expect("active benchmark metadata");
        let failed = || Verdict::No { reasons: vec![Reason::ExportFailed] };
        let (mut verdict, mut status, mut code) = match result {
            Ok(published) => {
                run.state = SaveState::Saved;
                run.path = Some(path);
                published
            }
            Err(failure) => {
                let code = failure.code();
                self.reporter.refused(&[failure]);
                run.state = SaveState::Failed;
                run.summary = None;
                (failed(), cli::Status::ExportFailed, code)
            }
        };
        run.final_verdict = Some(verdict.clone());
        if let Err(failure) = write_atomic_json(&self.link.path, &state.file) {
            code = failure.code();
            status = cli::Status::ExportFailed;
            let run = state
                .file
                .runs
                .last_mut()
                .expect("active benchmark metadata");
            run.state = SaveState::Failed;
            run.path = None;
            verdict = failed();
            run.final_verdict = Some(verdict.clone());
            self.reporter.refused(&[failure]);
        }
        let run = state.file.runs.last().expect("active benchmark metadata");
        self.reporter.event(Event::BenchmarkEnded {
            run: run.run_id.clone(),
            code,
            status,
            verdict,
            path: run.path.clone(),
        });
        state.exit_code = Some(code);
    }

    fn update(&self, file: &SessionFile) {
        if let Err(failure) = write_atomic_json(&self.link.path, file) {
            self.reporter.refused(&[failure]);
        }
    }
}

fn next_id(file: &SessionFile) -> String {
    format!("{}-{}", file.session_id, file.runs.len() + 1)
}

fn last_id(file: &SessionFile) -> String {
    file.runs
        .last()
        .expect("active benchmark metadata")
        .run_id
        .clone()
}

fn write_atomic_json(path: &Path, file: &impl Serialize) -> Result<(), Failure> {
    let parent = path.parent().expect("absolute benchmark session path");
    fs::create_dir_all(parent).at(parent.display())?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).at(parent.display())?;
    serde_json::to_writer(temporary.as_file_mut(), file).map_err(cli::tool_failure)?;
    temporary.as_file_mut().sync_all().at(path.display())?;
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .at(path.display())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    use pengvin_loader::settings::{SessionRunState, SessionView};
    use serde_json::json;

    use super::*;
    use crate::benchmark::stats::test_fixture::{MEASURED_START, complete_run};
    use crate::benchmark::{Event, FocusLoss, MonotonicNs, PresentId, PresentOutcome, Report};
    use crate::settings::Settings;

    const BUILD: &str = "pe-00000001-00000002-fixture";

    fn completed_flight(run_id: &str, route: RouteSelection<'_>) -> Evidence {
        let mut evidence = complete_run(&[16]);
        evidence.run_id = RunId(run_id.into());
        evidence.launch_snapshot = Some(provenance::sanitize_snapshot(
            evidence.run_id.clone(),
            [],
            [],
        ));
        evidence.provenance.title_build_id = Some(BUILD.into());
        evidence.requirements = route.requirements();
        evidence
    }

    #[test]
    fn a_restart_measures_elapsed_time_from_the_attempt_clock() {
        let origin = 1_000;
        for (case, now, restart, expected) in [
            ("before any restart", 4_000, None, Duration::from_nanos(3_000)),
            (
                "after a restart",
                8_000,
                Some(5_000),
                Duration::from_nanos(3_000),
            ),
            (
                "clock moves backwards",
                4_000,
                Some(5_000),
                Duration::ZERO,
            ),
        ] {
            assert_eq!(attempt_elapsed(origin, now, restart), expected, "{case}");
        }
    }

    #[test]
    fn a_restarted_attempt_reads_its_phase_and_clocks_from_one_snapshot() {
        let mut clock = HostClock::default();
        clock.begin_attempt(1_000, true);
        let first = clock.stop_times(0, 4_000);
        assert_eq!(first.phase, None);
        assert_eq!(
            first.startup,
            Duration::from_nanos(4_000),
            "the first startup window still counts the boot before the attempt"
        );
        assert_eq!(
            first.attempt,
            Duration::from_nanos(3_000),
            "the overall window counts from the attempt"
        );

        clock.phase = Some(Segment::Measured);
        clock.begin_attempt(200_000, false);
        let restarted = clock.stop_times(0, 201_000);
        assert_eq!(restarted.phase, None, "a new attempt clears the phase");
        assert_eq!(restarted.startup, Duration::from_nanos(1_000));
        assert_eq!(restarted.attempt, Duration::from_nanos(1_000));
    }

    #[test]
    fn a_completed_attempt_disarms_both_deadline_clocks() {
        let mut clock = HostClock::default();
        clock.begin_attempt(1_000, true);
        clock.phase = Some(Segment::Measured);

        // Act: the attempt finished long ago; the title now shows results or prepares Run again.
        clock.disarm();
        let after = clock.stop_times(0, 3_600_000_000_000);

        // Assert: neither the startup nor the overall deadline can fire without a live attempt.
        assert_eq!(after.phase, None, "a completed attempt has no live phase");
        assert_eq!(
            after.startup,
            Duration::ZERO,
            "the startup deadline outlived its attempt"
        );
        assert_eq!(
            after.attempt,
            Duration::ZERO,
            "the overall deadline outlived its attempt"
        );
    }

    #[test]
    fn the_reported_display_reaches_the_session_file_the_results_card_reads() {
        let root = tempfile::tempdir().unwrap();
        let reporter = Reporter::recording();
        let resolved = Resolved {
            settings: Settings::default(),
            origins: Default::default(),
            file: root.path().join("config.toml"),
            found: false,
            profile: None,
            profiles: Vec::new(),
            explicit: Default::default(),
        };
        let route = RouteSelection::BuiltIn(None);
        let host = BenchmarkHost::open(
            cli::new_run_id().unwrap().0,
            Arc::new(BenchmarkLink::open(root.path().join("session.json")).unwrap()),
            root.path().join("exports"),
            route,
            None,
            &reporter,
            Box::new(|id| {
                let mut evidence = complete_run(&[16]);
                evidence.run_id = id.clone();
                evidence.requirements = route.requirements();
                evidence.launch_snapshot = Some(provenance::snapshot(
                    id,
                    &resolved,
                    &Default::default(),
                    spec::driver_variable,
                ));
                evidence
            }),
            None,
        )
        .unwrap();

        host.heard(
            &Message::BenchmarkDisplay {
                output: [2560, 1440],
                render: [1706, 960],
                upscaler: "title".into(),
                frame_generation: true,
            },
            0,
        );

        let file: serde_json::Value =
            serde_json::from_slice(&fs::read(&host.link.path).unwrap()).unwrap();
        assert_eq!(file["system"]["output_extent_px"], json!([2560, 1440]));
        assert_eq!(file["system"]["render_extent_px"], json!([1706, 960]));
        assert_eq!(file["system"]["upscaler"], json!("title"));
        assert_eq!(file["system"]["frame_generation"], json!(true));

        // The swapchain reported afterwards that generation could not run: the card must agree.
        host.heard(&Message::BenchmarkFrameGeneration { active: false }, 0);
        let file: serde_json::Value =
            serde_json::from_slice(&fs::read(&host.link.path).unwrap()).unwrap();
        assert_eq!(file["system"]["frame_generation"], json!(false));
    }

    #[test]
    fn an_uncertified_export_can_certify_the_next_embedded_flight() {
        let home = tempfile::tempdir().unwrap();
        let certificate_path = home.path().join("benchmark-route.json");
        let exports = home.path().join("benchmarks");
        let first = "1234567890abcdef1234567890abcdef-1";
        assert!(Certificate::read(&certificate_path).unwrap().is_none());
        assert!(Certificate::certify(home.path(), first, BUILD).is_err());
        let evidence = completed_flight(first, RouteSelection::BuiltIn(None));
        let (report, _) = cli::report(evidence, cli::Status::Completed).unwrap();
        assert_eq!(
            report.verdict,
            Verdict::No {
                reasons: vec![Reason::Uncertified]
            }
        );
        fs::create_dir(&exports).unwrap();
        let export_path = exports.join(format!("{first}.json"));
        export::write(&report, &export_path).unwrap();

        Certificate::certify(home.path(), first, BUILD).unwrap();

        let bytes = fs::read(&certificate_path).unwrap();
        let document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            document,
            json!({
                "schema_version": 2,
                "route_hash": "656e5d596be3663ccb21958b04e32f1d4350074b1ef8200520ea11482b53d480",
                "title_build_id": BUILD,
                "offline_report_digest": blake3::hash(OFFLINE_ROUTE_REPORT).to_hex().as_str(),
                "live_flight": {
                    "run_id": first,
                    "export_digest": blake3::hash(&fs::read(&export_path).unwrap()).to_hex().as_str(),
                },
                "clearance": "not_proven",
                "clipping_timing_impact": "unproven",
            })
        );
        let certificate = Certificate::read(&certificate_path).unwrap().unwrap();
        let second = "1234567890abcdef1234567890abcdef-2";
        let evidence = completed_flight(second, RouteSelection::BuiltIn(Some(&certificate)));
        let (report, _) = cli::report(evidence, cli::Status::Completed).unwrap();
        assert_eq!(report.verdict, Verdict::Yes);
        assert!(report.statistics.is_some());
        let next_export = exports.join(format!("{second}.json"));
        export::write(&report, &next_export).unwrap();
        let exported: serde_json::Value =
            serde_json::from_slice(&fs::read(next_export).unwrap()).unwrap();
        assert_eq!(
            exported["evidence"]["launch_snapshot"]["conditions"],
            json!({"clock": "12:00:00", "weather": "sunny", "max_wanted_level": 0, "invincible": true})
        );

        let mut stale = document;
        stale["offline_report_digest"] = json!("01".repeat(32));
        write_atomic_json(&certificate_path, &stale).unwrap();
        assert!(Certificate::read(&certificate_path).is_err());
    }

    #[test]
    fn certify_requires_complete_fault_free_evidence_from_the_embedded_flight() {
        let home = tempfile::tempdir().unwrap();
        let exports = home.path().join("benchmarks");
        fs::create_dir(&exports).unwrap();
        let run_id = "1234567890abcdef1234567890abcdef-1";
        let export_path = exports.join(format!("{run_id}.json"));
        let certificate_path = home.path().join("benchmark-route.json");
        let evidence = completed_flight(run_id, RouteSelection::BuiltIn(None));
        let (report, _) = cli::report(evidence, cli::Status::Completed).unwrap();
        export::write(&report, &export_path).unwrap();
        Certificate::certify(home.path(), run_id, BUILD).unwrap();
        let installed = fs::read(&certificate_path).unwrap();
        type Change = fn(&mut Evidence);
        let cases: [(&str, Change); 11] = [
            ("missing fault sample", |e| e.checks.card_faults = None),
            ("card fault", |e| e.checks.card_faults = Some(1)),
            ("other build", |e| {
                e.provenance.title_build_id = Some("pe-00000001-00000003-fixture".into())
            }),
            ("other route", |e| {
                e.route_hash = Some(RouteHash("a".repeat(64)))
            }),
            ("missing route hash", |e| e.route_hash = None),
            ("manual copy of embedded route", |e| {
                e.requirements = RouteSelection::Manual(Path::new("copy.txt")).requirements();
            }),
            ("missing boundary", |e| {
                e.events[0].kind = EventKind::Resources {
                    ram_bytes: None,
                    vram_bytes: None,
                }
            }),
            ("retake", |e| e.events[1].kind = EventKind::CameraRetaken),
            ("route aborted", |e| {
                e.events[1].kind = EventKind::RouteAborted
            }),
            ("interrupted", |e| {
                let end = e.events.len() - 2;
                e.events[end].kind = EventKind::RunEnded {
                    outcome: RunOutcome::Interrupted,
                };
            }),
            ("incomplete flush", |e| {
                e.events.last_mut().unwrap().kind = EventKind::Flush {
                    outcome: crate::benchmark::FlushOutcome::Incomplete,
                    lost_events: 0,
                }
            }),
        ];
        for (name, change) in cases {
            let mut evidence = report.evidence.clone();
            change(&mut evidence);
            let (changed, _) = cli::report(evidence, cli::Status::Completed).unwrap();
            export::write(&changed, &export_path).unwrap();
            assert!(
                Certificate::certify(home.path(), run_id, BUILD).is_err(),
                "{name}"
            );
            assert_eq!(fs::read(&certificate_path).unwrap(), installed, "{name}");
        }
    }

    fn send(script: &mut String, message: Message) {
        use std::fmt::Write;
        let line = serde_json::to_string(&message)
            .unwrap()
            .replace('\'', "'\\''");
        writeln!(script, "printf '%s\\n' '{line}' >&\"$5\"").unwrap();
    }

    fn run_message(script: &mut String, run_id: &str, payload: Message) {
        send(
            script,
            Message::BenchmarkRun {
                run_id: run_id.into(),
                payload: Box::new(payload),
            },
        );
    }

    fn fixture_cache(listed: usize) -> ShaderObjectCache {
        ShaderObjectCache { key: "v2-0123456789abcdef".into(), listed }
    }

    fn fake_title(host: &BenchmarkHost<'_>, scenario: &str, focus_loss: Option<FocusLoss>) -> Ran {
        let _serial = crate::run::TEST_SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        use std::fmt::Write;
        let root = host.link.path.parent().unwrap();
        let executable = root.join("fake-title");
        let mut script = String::from(
            r#"#!/bin/bash
set -eu
handoff=$(cat "/proc/self/fd/$3")
[[ $handoff =~ \"ack_fd\":([0-9]+) ]]
ack=${BASH_REMATCH[1]}
[[ $handoff == *"\"benchmark_session\":\"$SESSION_FILE\""* ]]
"#,
        );
        send(
            &mut script,
            Message::BenchmarkTitle {
                build_id: BUILD.into(),
            },
        );
        let attempts = match scenario {
            "retry" => 3,
            "unstarted-crash" => {
                script.push_str("kill -KILL $$\n");
                0
            }
            _ => 1,
        };
        for index in 1..=attempts {
            let run_id = format!("{}-{index}", host.id());
            run_message(
                &mut script,
                &run_id,
                Message::BenchmarkStarted {
                    epoch: 0,
                    hash: Some(RouteHash(builtin_benchmark_route_hash())),
                    launch: scenario == "retry" && index == 1,
                    shader_object_cache: (scenario == "retry" && index > 1).then(|| fixture_cache(index)),
                },
            );
            if scenario == "retry" && index == 1 {
                send(&mut script, Message::BenchmarkCacheOpened { cache: fixture_cache(0) });
            }
            if index == 2 {
                let other = format!("{}-1", host.id());
                run_message(
                    &mut script,
                    &other,
                    Message::BenchmarkEvent {
                        event: Event {
                            seq: 4,
                            at_ns: MonotonicNs(100),
                            kind: EventKind::Present {
                                present_id: PresentId(1234),
                                outcome: PresentOutcome::Accepted,
                                work: None,
                                timing: Default::default(),
                            },
                        },
                    },
                );
                run_message(
                    &mut script,
                    &other,
                    Message::BenchmarkFlush {
                        seq: 5,
                        at_ns: MonotonicNs(100),
                        lost_events: 0,
                        no_present_progress: false,
                    },
                );
                writeln!(
                    script,
                    r#"IFS= read -r -t 2 received <&"$ack"
[[ $received == '{other} failed' ]]"#
                )
                .unwrap();
            }
            if let Some(loss) = focus_loss {
                let mut events = complete_run(&[16, 16]).events;
                let flush = events.pop().unwrap();
                events.push(Event {
                    seq: flush.seq,
                    at_ns: flush.at_ns,
                    kind: EventKind::FocusRun { losses: vec![loss] },
                });
                for event in events {
                    run_message(&mut script, &run_id, Message::BenchmarkEvent { event });
                }
                run_message(
                    &mut script,
                    &run_id,
                    Message::BenchmarkFlush {
                        seq: flush.seq + 1,
                        at_ns: flush.at_ns,
                        lost_events: 0,
                        no_present_progress: false,
                    },
                );
            } else {
                run_message(
                    &mut script,
                    &run_id,
                    Message::BenchmarkEvent {
                        event: Event {
                            seq: 1,
                            at_ns: MonotonicNs(0),
                            kind: EventKind::SegmentStarted {
                                segment: Segment::Warmup,
                            },
                        },
                    },
                );
                if scenario == "crash" {
                    script.push_str("kill -KILL $$\n");
                    break;
                }
                if scenario == "cancel" {
                    script.push_str("exec /bin/sleep 30\n");
                    break;
                }
                run_message(
                    &mut script,
                    &run_id,
                    Message::BenchmarkEvent {
                        event: Event {
                            seq: 2,
                            at_ns: MonotonicNs(100),
                            kind: EventKind::RunEnded {
                                outcome: crate::benchmark::RunOutcome::Interrupted,
                            },
                        },
                    },
                );
                run_message(
                    &mut script,
                    &run_id,
                    Message::BenchmarkFlush {
                        seq: 3,
                        at_ns: MonotonicNs(200),
                        lost_events: 0,
                        no_present_progress: false,
                    },
                );
            }
            let expected = if matches!(scenario, "failed" | "session-failed") {
                "failed"
            } else {
                "saved"
            };
            writeln!(
                script,
                r#"IFS= read -r -t 2 received <&"$ack"
[[ $received == '{run_id} {expected}' ]]"#
            )
            .unwrap();
            if scenario != "session-failed" {
                writeln!(
                    script,
                    r#"[[ $(<"$SESSION_FILE") == *'"run_id":"{run_id}","state":"{expected}"'* ]]"#
                )
                .unwrap();
            }
            if expected == "saved" {
                writeln!(script, "[[ -f \"$EXPORT_DIRECTORY/{run_id}.json\" ]]").unwrap();
            }
        }
        fs::write(&executable, script).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let mut title = Spec {
            unit: None,
            exe: executable,
            command: "title",
            env: [
                ("SESSION_FILE".into(), host.link.path.display().to_string()),
                (
                    "EXPORT_DIRECTORY".into(),
                    host.directory.display().to_string(),
                ),
            ]
            .into(),
            handoff: TitleHandoff {
                settings: Settings::default(),
                auto_pager: false,
                written: Default::default(),
                exe: PathBuf::from("fixture"),
                probes: None,
                benchmark: None,
            },
            channel: true,
            inherit: vec![],
            tail: vec![],
        };
        host.wire(&mut title);
        let start = Instant::now();
        child::supervised(
            &title,
            host.reporter,
            None,
            child::Supervision {
                heard: &|message, lost| host.heard(message, lost),
                stop: &|| {
                    if scenario == "cancel" && host.phase() == Some(Segment::Warmup) {
                        return Some(Stop::Cancelled);
                    }
                    (start.elapsed() >= Duration::from_secs(3)).then_some(Stop::Timeout)
                },
            },
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn an_abandoned_run_lets_the_titles_next_run_start() {
        for started in [true, false] {
            // Arrange: a host whose first run the title lost, after or before its start arrived.
            let root = tempfile::tempdir().unwrap();
            let reporter = Reporter::recording();
            let route = RouteSelection::BuiltIn(None);
            let session_id = cli::new_run_id().unwrap().0;
            let host = BenchmarkHost::open(
                session_id.clone(),
                Arc::new(BenchmarkLink::open(root.path().join("session.json")).unwrap()),
                root.path().join("exports"),
                route,
                None,
                &reporter,
                Box::new(|id| {
                    let mut evidence = complete_run(&[16]);
                    evidence.run_id = id.clone();
                    evidence.requirements = route.requirements();
                    evidence
                }),
                None,
            )
            .unwrap();
            let run = |index: usize, payload: Message| Message::BenchmarkRun {
                run_id: format!("{session_id}-{index}"),
                payload: Box::new(payload),
            };
            let start = || Message::BenchmarkStarted { epoch: 0, hash: None, launch: false, shader_object_cache: None };
            if started {
                host.heard(&run(1, start()), 0);
            }

            // Act
            host.heard(&run(1, Message::BenchmarkAbandoned), 0);
            let timed_after_abandon = host.clock().armed;
            host.heard(&run(2, start()), 0);

            // Assert: the lost run is ended, not left saving, and the next run is the host's current one.
            let view: SessionView = serde_json::from_reader(File::open(&host.link.path).unwrap()).unwrap();
            assert_eq!(view.runs.len(), 2, "started={started}");
            assert!(!matches!(view.runs[0].state, SessionRunState::Saving), "started={started}");
            assert_eq!(view.runs[1].run_id, format!("{session_id}-2"), "started={started}");
            assert!(host.state().attempt.is_some(), "started={started}");
            assert!(!timed_after_abandon, "started={started}: no deadline runs on the lost run's card");
        }
    }

    #[test]
    fn benchmark_child_observes_its_saved_or_failed_export_before_acknowledged_exit() {
        for scenario in ["retry", "failed", "session-failed", "crash", "cancel", "unstarted-crash"] {
            let root = tempfile::tempdir().unwrap();
            let route = RouteSelection::BuiltIn(None);
            let exports = root.path().join("exports");
            if scenario == "failed" {
                fs::write(&exports, b"cannot create a report inside a file").unwrap();
            }
            let reporter = Reporter::recording();
            let resolved = Resolved {
                settings: Settings::default(),
                origins: Default::default(),
                file: root.path().join("config.toml"),
                found: false,
                profile: None,
                profiles: Vec::new(),
                explicit: Default::default(),
            };
            let host = BenchmarkHost::open(
                cli::new_run_id().unwrap().0,
                Arc::new(BenchmarkLink::open(root.path().join("session.json")).unwrap()),
                exports.clone(),
                route,
                None,
                &reporter,
                Box::new(|id| {
                    let mut evidence = complete_run(&[16]);
                    evidence.run_id = id.clone();
                    evidence.events.clear();
                    evidence.route_hash = None;
                    evidence.requirements = route.requirements();
                    evidence.launch_snapshot = Some(provenance::snapshot(
                        id,
                        &resolved,
                        &Default::default(),
                        spec::driver_variable,
                    ));
                    evidence
                }),
                None,
            )
            .unwrap();
            if scenario == "session-failed" {
                fs::remove_file(&host.link.path).unwrap();
                fs::create_dir(&host.link.path).unwrap();
            }

            let ran = fake_title(&host, scenario, None);
            if matches!(scenario, "crash" | "unstarted-crash") {
                assert_eq!(ran.exit, Exit::Signal(libc::SIGKILL));
            } else if scenario == "cancel" {
                assert_eq!(ran.stop, Some(Stop::Cancelled));
            } else {
                assert_eq!(ran.exit, Exit::Code(0), "{scenario}");
            }
            let result = Ok(Some(ran));
            let code = host.finish(&result, false, None);
            host.finish(&result, false, None);
            if matches!(scenario, "failed" | "session-failed") {
                assert_ne!(code, Some(0), "{scenario}");
            }
            let events = reporter.take_recorded();
            let lifecycle: Vec<_> = events
                .iter()
                .filter(|event| matches!(event["event"].as_str(), Some("started" | "ended")))
                .collect();
            if scenario == "session-failed" {
                let ended: Vec<_> = lifecycle
                    .iter()
                    .filter(|event| event["event"] == "ended")
                    .collect();
                assert_eq!(ended.len(), 1, "{scenario}");
                assert_eq!(ended[0]["status"], "export_failed", "{scenario}");
                assert!(ended[0]["path"].is_null(), "{scenario}");
                continue;
            }
            let view: SessionView =
                serde_json::from_reader(File::open(&host.link.path).unwrap()).unwrap();
            if scenario == "unstarted-crash" {
                assert!(view.runs.is_empty());
                assert!(lifecycle.is_empty());
                assert!(!exports.exists());
                continue;
            }
            let count = if scenario == "retry" { 3 } else { 1 };
            assert_eq!(view.runs.len(), count, "{scenario}");
            assert_eq!(lifecycle.len(), count * 2, "{scenario}");
            for (index, run) in view.runs.iter().enumerate() {
                let expected_id = format!("{}-{}", view.session_id, index + 1);
                assert_eq!(run.run_id, expected_id);
                let started = lifecycle[index * 2];
                let ended = lifecycle[index * 2 + 1];
                assert_eq!(started["event"], "started");
                assert_eq!(ended["event"], "ended");
                assert_eq!(started["run"], expected_id);
                assert_eq!(ended["run"], expected_id);
                assert!(valid_run_id(started["run"].as_str().unwrap()));
                if scenario == "failed" {
                    assert!(matches!(run.state, SessionRunState::Failed));
                    assert!(run.path.is_none());
                    continue;
                }
                assert!(matches!(run.state, SessionRunState::Saved));
                let path = exports.join(format!("{expected_id}.json"));
                assert_eq!(run.path.as_ref(), Some(&path));
                assert_eq!(ended["path"], path.to_str().unwrap());
                let report: Report = serde_json::from_reader(File::open(path).unwrap()).unwrap();
                assert_eq!(report.evidence.run_id.0, expected_id);
                if scenario == "retry" {
                    let listed = if index == 0 { 0 } else { index + 1 };
                    assert_eq!(report.evidence.provenance.shader_object_cache, Some(fixture_cache(listed)));
                    assert_eq!(
                        report.evidence.provenance.cache,
                        Some(if index == 0 { crate::benchmark::CacheState::Cold } else { crate::benchmark::CacheState::Warm })
                    );
                }
                let Verdict::No { reasons } = &report.verdict else {
                    panic!("{scenario} must be invalid");
                };
                if matches!(scenario, "crash" | "cancel") {
                    assert!(reasons.contains(&Reason::IncompleteFlush));
                }
                assert!(
                    report
                        .evidence
                        .events
                        .iter()
                        .all(|event| !matches!(event.kind, EventKind::Present { .. }))
                );
                assert!(
                    matches!(report.evidence.events.last().unwrap().kind, EventKind::Flush { lost_events, .. }
                    if lost_events == if index == 1 { 2 } else { 0 })
                );
            }
        }
    }

    #[test]
    fn the_handoff_carries_the_host_results_presentation() {
        let root = tempfile::tempdir().unwrap();
        let reporter = Reporter::recording();
        let route = RouteSelection::BuiltIn(None);
        let mut host = BenchmarkHost::open(
            cli::new_run_id().unwrap().0,
            Arc::new(BenchmarkLink::open(root.path().join("session.json")).unwrap()),
            root.path().join("exports"),
            route,
            None,
            &reporter,
            Box::new(|id| {
                let mut evidence = complete_run(&[16]);
                evidence.run_id = id;
                evidence
            }),
            None,
        )
        .unwrap();
        let title = |host: &BenchmarkHost<'_>| {
            let mut title = Spec {
                unit: None,
                exe: PathBuf::from("unused"),
                command: "title",
                env: Default::default(),
                handoff: TitleHandoff {
                    settings: Settings::default(),
                    auto_pager: false,
                    written: Default::default(),
                    exe: PathBuf::from("fixture"),
                    probes: None,
                    benchmark: None,
                },
                channel: true,
                inherit: vec![],
                tail: vec![],
            };
            host.wire(&mut title);
            title
        };
        assert_eq!(
            title(&host).handoff.benchmark.unwrap().presentation,
            ResultsPresentation::Screen
        );
        host.set_presentation(ResultsPresentation::Silent);
        assert_eq!(
            title(&host).handoff.benchmark.unwrap().presentation,
            ResultsPresentation::Silent
        );
    }

    #[test]
    fn the_child_finishes_and_saves_with_only_measured_focus_loss_disqualified() {
        let start = MEASURED_START;
        let end = start + 33_000_000;
        for (case, input, expected) in [
            (
                "mid-flight",
                (start + 1_000_000, start + 20_000_000),
                Some((start + 1_000_000, start + 20_000_000)),
            ),
            (
                "crosses opening",
                (start - 10, start + 10),
                Some((start, start + 10)),
            ),
            (
                "crosses closing",
                (end - 10, end + 10),
                Some((end - 10, end)),
            ),
            ("warmup only", (start - 10, start), None),
            ("cooldown only", (end, end + 10), None),
        ] {
            let span = |(start_ns, end_ns)| FocusLoss {
                start_ns: MonotonicNs(start_ns),
                end_ns: MonotonicNs(end_ns),
            };
            let root = tempfile::tempdir().unwrap();
            let reporter = Reporter::recording();
            let route = RouteSelection::BuiltIn(None);
            let host = BenchmarkHost::open(
                cli::new_run_id().unwrap().0,
                Arc::new(BenchmarkLink::open(root.path().join("session.json")).unwrap()),
                root.path().join("exports"),
                route,
                None,
                &reporter,
                Box::new(|id| {
                    let mut evidence = completed_flight(&id.0, route);
                    evidence.events.clear();
                    evidence.route_hash = None;
                    evidence
                }),
                None,
            )
            .unwrap();

            let ran = fake_title(&host, "focus", Some(span(input)));

            assert_eq!(ran.exit, Exit::Code(0), "{case}");
            let view: SessionView =
                serde_json::from_reader(File::open(&host.link.path).unwrap()).unwrap();
            let [run] = view.runs.as_slice() else {
                panic!("{case}: expected one completed attempt");
            };
            assert!(matches!(run.state, SessionRunState::Saved), "{case}");
            let report: Report =
                serde_json::from_reader(File::open(run.path.as_ref().unwrap()).unwrap()).unwrap();
            assert!(
                report.evidence.events.iter().any(|event| matches!(
                    event.kind,
                    EventKind::RunEnded {
                        outcome: RunOutcome::Completed
                    }
                )),
                "{case}"
            );
            assert!(
                report
                    .statistics
                    .as_ref()
                    .is_some_and(|stats| stats.interval_count == 2),
                "{case}"
            );
            assert_eq!(
                report
                    .evidence
                    .events
                    .iter()
                    .find_map(|event| match &event.kind {
                        EventKind::FocusRun { losses } => Some(losses.clone()),
                        _ => None,
                    }),
                Some(expected.map(span).into_iter().collect()),
                "{case}",
            );
            let Verdict::No { reasons } = report.verdict else {
                panic!("{case}: expected a verdict for an uncertified route");
            };
            assert_eq!(
                reasons.contains(&Reason::FocusLost),
                expected.is_some(),
                "{case}"
            );
            assert!(!reasons.contains(&Reason::RouteAborted), "{case}");
        }
    }
}
