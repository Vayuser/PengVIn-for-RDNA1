pub use crate::executor::Tasks;
pub use crate::model::{FrameProgress, Mode, Pace, Progress, RouteProgress, Stage};
use crate::{
    Services,
    executor::{Checkpoint, Executor, Source, Work},
    model::{Capabilities, Execution, Failure, Hardware, Lease, Offer, Outcome, Record, Stopped},
    sandbox, source, storage,
    wire::{Client, Request, Response},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

#[derive(Clone, Copy)]
pub enum TimeLimit {
    Until(u64),
    Unlimited,
}

impl TimeLimit {
    pub fn deadline(self) -> Option<u64> {
        match self {
            Self::Until(end) => Some(end),
            Self::Unlimited => None,
        }
    }
}

pub enum Command {
    Refresh {
        profile: Option<String>,
    },
    Preview {
        id: i64,
    },
    Detail(String),
    Review {
        id: String,
        send: bool,
    },
    Run {
        id: i64,
    },
    Automatic {
        seconds: Option<u64>,
        profile: Option<String>,
    },
    Pause(std::sync::mpsc::Sender<()>),
    Hold,
    Continue,
    Resume,
    Stop,
    Exit,
}
pub struct Listing {
    pub blocked: Option<String>,
    pub offer: crate::model::Offer,
    pub seconds: u64,
    pub preparing: bool,
    pub completed: usize,
}
pub enum Event {
    Setup(Option<String>),
    StartResult(Result<()>),
    Closed(String),
    Available {
        offers: Vec<Listing>,
        unavailable_reason: Option<String>,
        gpu: String,
        profile: Option<String>,
    },
    History {
        rows: Vec<serde_json::Value>,
    },
    Detail {
        id: String,
        row: Result<serde_json::Value>,
    },
    Preview {
        id: i64,
        patches: Result<Vec<String>>,
    },
    Progress {
        id: i64,
        device: bool,
        title: String,
        progress: Progress,
        tasks: Option<Tasks>,
    },
    Automatic(Option<TimeLimit>),
    Error {
        message: String,
    },
    Idle,
    Held,
    Paused,
}
type Emit = Arc<dyn Fn(Event) -> Result<()> + Send + Sync>;
const REVIEW: &str = "review-screenshots-v1";
const HELD: i64 = 4;
const WITHHELD: i64 = 5;
pub fn reviews_screenshots() -> bool {
    storage::root().join(REVIEW).try_exists().unwrap_or(true)
}
pub fn review_screenshots(on: bool) -> Result<()> {
    let root = storage::root();
    let path = root.join(REVIEW);
    let result = if on {
        storage::folder(&root)?;
        std::fs::File::create_new(&path).map(drop)
    } else {
        std::fs::remove_file(&path)
    };
    match result {
        Err(error) if path.try_exists().ok() != Some(on) => {
            Err(error).context("Could not save the screenshot review choice")
        }
        _ => Ok(()),
    }
}
struct Download<'a> {
    client: &'a Client,
    experiment: i64,
    lease: Option<&'a str>,
}
impl Source for Download<'_> {
    async fn fetch(&self, payload: &str) -> Result<Vec<u8>> {
        let fetch = || {
            self.client.ask(Request::Fetch {
                lease: self.lease.map(str::to_owned),
                experiment: self.experiment,
                payload: payload.to_owned(),
            })
        };
        let response = match fetch().await {
            Err(error) if crate::wire::download_interrupted(&error) => fetch().await?,
            result => result?,
        };
        match response {
            Response::Delta(bytes) => Ok(bytes),
            _ => anyhow::bail!("invalid experiment download"),
        }
    }
}
struct History {
    db: Connection,
}
impl History {
    fn open() -> Result<Self> {
        let path = storage::root();
        storage::folder(&path)?;
        let db = Connection::open(path.join("runs.sqlite"))?;
        db.execute_batch("PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS running(host TEXT PRIMARY KEY, id TEXT NOT NULL, at INTEGER NOT NULL, data BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS records(id TEXT PRIMARY KEY, host TEXT NOT NULL, at INTEGER NOT NULL, data BLOB NOT NULL, pending INTEGER NOT NULL, completed INTEGER);
            CREATE INDEX IF NOT EXISTS completed_experiments ON records(host, pending, completed);
            CREATE INDEX IF NOT EXISTS recent_records ON records(at DESC);
            CREATE TABLE IF NOT EXISTS summaries(id TEXT PRIMARY KEY REFERENCES records(id) ON DELETE CASCADE,view TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS attempts(id TEXT PRIMARY KEY REFERENCES records(id) ON DELETE CASCADE,at INTEGER NOT NULL);")?;
        Ok(Self { db })
    }
    fn claim(&self, host: &str) -> Result<Option<std::fs::File>> {
        let Some(lock) = storage::lock(&storage::root().join(format!("{host}.run.lock")))? else {
            return Ok(None);
        };
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO records SELECT id,host,at,data,1,NULL FROM running WHERE host=?1",
            [host],
        )?;
        tx.execute("DELETE FROM running WHERE host=?1", [host])?;
        tx.commit()?;
        Ok(Some(lock))
    }
    fn mark(
        &mut self,
        host: &str,
        lease: &Lease,
        hardware: &Hardware,
        stage: Stage,
        step: usize,
    ) -> Result<()> {
        let mut stopped = Stopped::at(&lease.offer.experiment, stage, step);
        stopped.reason = Some("PengVIn closed before the run finished".into());
        let record = Record {
            lease: lease.clone(),
            hardware: hardware.clone(),
            at: storage::now(),
            execution: Execution {
                outcome: Outcome::Failed,
                failure: Some(Failure::Interrupted),
                stopped: Some(stopped),
                build_log: None,
                preparations: Vec::new(),
                traces: Vec::new(),
                measurements: Vec::new(),
            },
        };
        self.db.execute(
            "INSERT OR REPLACE INTO running VALUES(?1,?2,?3,?4)",
            params![
                host,
                lease.id,
                record.at as i64,
                zstd::bulk::compress(&serde_json::to_vec(&record)?, 1)?
            ],
        )?;
        Ok(())
    }
    fn clear(&self, host: &str, lease: &str) -> Result<()> {
        self.db.execute("DELETE FROM running WHERE host=?1 AND id=?2", params![host, lease])?;
        Ok(())
    }
    fn add(&self, host: &str, r: &Record, review: bool) -> Result<()> {
        self.db.execute(
            "INSERT INTO records VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(id) DO NOTHING",
            params![
                r.lease.id,
                host,
                r.at as i64,
                zstd::bulk::compress(&serde_json::to_vec(r)?, 3)?,
                if r.execution.outcome == Outcome::Cancelled {
                    3
                } else if review {
                    HELD
                } else {
                    1
                },
                (r.execution.outcome == Outcome::Completed).then_some(r.lease.offer.id)
            ],
        )?;
        Ok(())
    }
    fn unavailable(&self, host: &str) -> Result<HashSet<(i64, String)>> {
        let mut q = self.db.prepare(
            "SELECT r.id,r.completed IS NOT NULL AND r.pending<>2,json_extract(s.view,'$.id'),
                    json_extract(s.view,'$.revision'),CASE WHEN s.id IS NULL THEN r.data END
             FROM records r LEFT JOIN summaries s ON s.id=r.id AND json_type(s.view,'$.revision')='text'
             WHERE r.host=?1 AND r.pending IN (0,1,2,4,5)",
        )?;
        let mut rows = q.query([host])?;
        let mut attempts = std::collections::HashMap::new();
        while let Some(row) = rows.next()? {
            let key = if let Some(revision) = row.get::<_, Option<String>>(3)? {
                (row.get(2)?, revision)
            } else {
                let record = storage::record(row.get_ref(4)?.as_blob()?)?;
                self.db.execute(
                    "INSERT OR REPLACE INTO summaries VALUES(?1,?2)",
                    params![row.get_ref(0)?.as_str()?, record.study_view().to_string()],
                )?;
                (record.lease.offer.id, record.lease.offer.experiment.revision())
            };
            let count = attempts.entry(key).or_insert(0u32);
            if row.get::<_, bool>(1)? {
                *count = crate::model::FAILURE_LIMIT;
            } else {
                *count += 1;
            }
        }
        Ok(attempts.into_iter().filter_map(|(key, count)| {
            (count >= crate::model::FAILURE_LIMIT).then_some(key)
        }).collect())
    }
    fn has_pending(&self, host: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM records WHERE host=?1 AND pending=1)",
            [host],
            |r| r.get(0),
        )?)
    }
    fn pending(&self, host: &str) -> Result<Vec<Record>> {
        let mut q=self.db.prepare("SELECT r.id,r.data FROM records r LEFT JOIN attempts a USING(id) WHERE r.host=?1 AND r.pending=1 ORDER BY a.at,r.at LIMIT 2")?;
        let mut rows = q.query([host])?;
        let mut pending = vec![];
        while let Some(row) = rows.next()? {
            self.db.execute(
                "INSERT OR REPLACE INTO attempts VALUES(?1,unixepoch())",
                [row.get::<_, String>(0)?],
            )?;
            pending.push(storage::record(&row.get::<_, Vec<u8>>(1)?)?);
        }
        Ok(pending)
    }
    fn sent(&self, id: &str, status: i64) -> Result<()> {
        self.db.execute("DELETE FROM attempts WHERE id=?1", [id])?;
        self.db.execute(
            "UPDATE records SET pending=?2 WHERE id=?1",
            params![id, status],
        )?;
        Ok(())
    }
    fn review(&self, id: &str, send: bool) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE records SET pending=?2 WHERE id=?1 AND pending=?3",
            params![id, if send { 1 } else { WITHHELD }, HELD],
        )? == 1)
    }
    fn detail(&self, id: &str) -> Result<serde_json::Value> {
        let (data, pending): (Vec<u8>, i64) =
            self.db
                .query_row("SELECT data,pending FROM records WHERE id=?1", [id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
        let mut row = storage::record(&data)?.study_detail()?;
        row["upload"] = pending.into();
        Ok(row)
    }
    fn emit(&self, emit: &Emit) -> Result<()> {
        let mut q = self.db.prepare(
            "SELECT r.id,r.pending,s.view,CASE WHEN s.id IS NULL THEN r.data END
             FROM records r LEFT JOIN summaries s ON s.id=r.id AND json_type(s.view,'$.revision')='text'
             WHERE r.pending=?1 OR r.id IN (SELECT id FROM records ORDER BY at DESC LIMIT 100)
             ORDER BY r.at DESC",
        )?;
        let mut items = q.query([HELD])?;
        let mut rows = Vec::new();
        while let Some(row) = items.next()? {
            let mut item: serde_json::Value = if let Some(view) = row.get::<_, Option<String>>(2)? {
                serde_json::from_str(&view)?
            } else {
                let item = storage::record(&row.get::<_, Vec<u8>>(3)?)?.study_view();
                self.db.execute(
                    "INSERT OR REPLACE INTO summaries VALUES(?1,?2)",
                    params![row.get::<_, String>(0)?, item.to_string()],
                )?;
                item
            };
            item["upload"] = row.get::<_, i64>(1)?.into();
            rows.push(item);
        }
        emit(Event::History { rows })
    }
}
struct Report {
    id: i64,
    progress: Progress,
    tasks: Option<Tasks>,
}
struct Active {
    _owner: std::fs::File,
    offer: Offer,
    started: Instant,
    id: i64,
    hardware: Hardware,
    cancel: watch::Sender<bool>,
    task: tokio::task::JoinHandle<Result<(Lease, Execution, Checkpoint)>>,
}
fn start(
    owner: std::fs::File,
    client: Client,
    mut worker: Executor,
    profile: Option<String>,
    caps: Capabilities,
    offer: Offer,
    tx: mpsc::UnboundedSender<Report>,
) -> Active {
    let (cancel, mut rx) = watch::channel(false);
    let started = Instant::now();
    let interrupt = cancel.clone();
    let id = offer.id;
    let saved = offer.clone();
    let mode = offer.experiment.settings.mode();
    let hardware = caps.hardware.clone();
    let device = hardware.clone();
    let task = tokio::spawn(async move {
        let current = (worker.services.profile)(profile.as_deref())?;
        ensure!(
            current.gpu == worker.profile.gpu,
            "Graphics card changed. Review the experiment again."
        );
        current.check(&offer.experiment)?;
        worker.profile = current;
        worker.checkpoint = Some(Checkpoint::new(
            &client.id(),
            offer.id,
            &offer.experiment,
            &caps.hardware,
            &worker,
        )?);
        let mut history = History::open()?;
        let host = client.id();
        let lease = client.reserve(offer.id, caps, &mut rx).await?;
        if lease.offer.experiment.authorize(lease.offer.id).is_err()
            || lease.offer.id != offer.id
            || serde_json::to_vec(&offer.experiment)?
                != serde_json::to_vec(&lease.offer.experiment)?
            || offer.deltas != lease.offer.deltas
        {
            let _ = client.ask(Request::Release { lease: lease.id }).await;
            anyhow::bail!("experiment changed; review it again");
        }
        let initial = Progress {
            mode,
            stage: Stage::Downloading,
            pass: 0,
            total: offer.deltas.len(),
            stage_started: Some(0),
            shaders: None,
            frames: None,
            elapsed: 0,
        };
        let (state, mut latest) = watch::channel(initial.clone());
        let mut previous = initial;
        let heartbeat = async {
            let mut tick = tokio::time::interval(Duration::from_secs(3));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last = None;

            loop {
                tick.tick().await;
                let elapsed = started.elapsed().as_secs();
                if last.is_some_and(|at| elapsed < at + 15)
                    && !latest.has_changed().unwrap_or(false)
                {
                    continue;
                }
                let mut progress = latest.borrow_and_update().clone();
                progress.elapsed = elapsed;
                let send = |progress| {
                    client.ask(Request::Progress {
                        lease: lease.id.clone(),
                        progress,
                    })
                };
                let Ok(response) = send(progress).await else {
                    continue;
                };
                last = Some(elapsed);
                if matches!(response, Response::Expired) {
                    let _ = interrupt.send(true);
                    break;
                }
            }
        };
        let source = Download {
            client: &client,
            experiment: offer.id,
            lease: Some(&lease.id),
        };
        let input = Work {
            experiment: &lease.offer.experiment,
            deltas: &lease.offer.deltas,
            source: &source,
        };
        let execution = {
            let run = worker.execute(&input, rx, |stage, pass, total, tasks| {
                let elapsed = started.elapsed().as_secs();
                if (stage, pass) != (previous.stage, previous.pass)
                    && matches!(stage, Stage::PreparingShaders | Stage::Benchmarking)
                    && let Err(error) = history.mark(&host, &lease, &device, stage, pass)
                {
                    eprintln!("Could not save experiment progress: {error}");
                }
                let same = stage == previous.stage
                    && pass == previous.pass
                    && !matches!(
                        tasks,
                        Some(Tasks::Benchmark {
                            frames: 0,
                            route: None,
                            ..
                        })
                    );
                let frames = if let Some(Tasks::Benchmark {
                    frames,
                    expected,
                    route,
                }) = tasks
                {
                    let old = previous.frames.filter(|_| same);
                    Some(FrameProgress {
                        done: frames,
                        advanced: old
                            .filter(|f| f.done == frames)
                            .map_or(elapsed, |f| f.advanced),
                        pace: Some(Pace {
                            expected,
                            route: route.map(|permille| RouteProgress {
                                permille,
                                advanced: old
                                    .and_then(|f| f.pace?.route)
                                    .filter(|r| r.permille == permille)
                                    .map_or(elapsed, |r| r.advanced),
                            }),
                        }),
                    })
                } else {
                    None
                };
                let shaders = if let Some(Tasks::Shaders(t)) = tasks {
                    Some(crate::model::ShaderProgress {
                        done: t.done,
                        total: t.total,
                        counts: Some(crate::model::ShaderCounts {
                            compiled: t.compiled,
                            cached: t.cached,
                            failed: t.failed,
                        }),
                        advanced: previous
                            .shaders
                            .filter(|p| same && p.done == t.done && p.total == t.total)
                            .map_or(elapsed, |p| p.advanced),
                    })
                } else {
                    None
                };
                let progress = Progress {
                    mode,
                    stage,
                    pass,
                    total,
                    elapsed,
                    shaders,
                    frames,
                    stage_started: if same {
                        previous.stage_started
                    } else {
                        Some(elapsed)
                    },
                };
                previous = progress.clone();
                let _ = state.send(progress.clone());
                let _ = tx.send(Report {
                    id,
                    progress,
                    tasks,
                });
            });
            tokio::pin!(run);
            tokio::select! { result=&mut run=>result, _=heartbeat=>(&mut run).await }
        };
        Ok((
            (*lease).clone(),
            execution,
            worker.checkpoint.take().unwrap(),
        ))
    });
    Active {
        _owner: owner,
        offer: saved,
        started,
        id,
        hardware,
        cancel,
        task,
    }
}
async fn uploads(pending: Vec<Record>, client: &Client) -> Vec<(String, i64)> {
    let mut completed = Vec::new();
    for record in pending {
        let id = record.lease.id;
        match client.submit(id.clone(), record.execution).await {
            Ok(Response::Accepted) => completed.push((id, 0)),
            Ok(Response::Expired) => completed.push((id, 2)),
            _ => continue,
        }
    }
    completed
}

struct Available {
    blocked: std::collections::HashMap<i64, String>,
    unavailable_reason: Option<String>,
    estimates: std::collections::HashMap<i64, (u64, usize, bool)>,
    worker: Executor,
    offers: Vec<Offer>,
    caps: Capabilities,
}

struct Refreshed {
    listing: Result<Available>,
    uploaded: Vec<(String, i64)>,
}

fn catalog_error(error: anyhow::Error) -> anyhow::Error {
    use iroh::endpoint::{ConnectError, ConnectingError, ConnectionError, TransportErrorCode};
    const NO_APPLICATION_PROTOCOL: u8 = 120;
    let message = match error.downcast_ref::<ConnectError>() {
        Some(
            ConnectError::Connection { source, .. }
            | ConnectError::Connecting {
                source: ConnectingError::ConnectionError { source, .. },
                ..
            },
        ) if matches!(source, ConnectionError::ConnectionClosed(close) if close.error_code == TransportErrorCode::crypto(NO_APPLICATION_PROTOCOL)) => {
            "The experiments server and this launcher use different versions."
        }
        _ => "Couldn’t reach the experiments server.",
    };
    error.context(message)
}

async fn list(
    browser: &Client,
    participant: Option<&Client>,
    until: Option<u64>,
    services: Services,
    profile: Option<String>,
    unavailable: HashSet<(i64, String)>,
    refresh_sources: bool,
) -> Result<Available> {
    let mut sources = source::Sources::open(&source::checkout(), refresh_sources).await;
    let bases = sources.bases();
    let mut unavailable_reason = None;
    let mut blocked = std::collections::HashMap::new();
    ensure!(
        !bases.is_empty(),
        "{}",
        if sources.remote_discovery() == source::RemoteDiscovery::Disabled {
            source::REMOTE_DISCOVERY_DISABLED
        } else {
            "No source snapshot is available for experiments."
        }
    );
    let profile = (services.profile)(profile.as_deref())?;
    let compiler = sandbox::last_compiler().unwrap_or_else(|| "unknown".into());
    let mut worker = Executor::new(services, profile, bases, compiler)?;
    let mut caps = Capabilities {
        protocol: crate::model::PROTOCOL,
        radv: crate::radv::available(&worker.profile).then(crate::radv::recipe),
        schedule: Vec::new(),
        until,
        hardware: worker.hardware.clone(),
        bases: worker.bases.iter().map(|b| b.id.clone()).collect(),
        cached: worker.cached(),
        save_cached: crate::save::Save::cached().is_some(),
    };
    caps.validate()?;
    let mut offers = Vec::new();
    let locality = crate::cache::Locality::read(&caps.hardware);
    let mut estimates = std::collections::HashMap::new();
    let mut offset = 0;
    loop {
        let (protocol, Response::Catalog { listings, more }) = browser
            .ask_versioned(Request::Browse { offset })
            .await
            .map_err(catalog_error)?
        else {
            anyhow::bail!("Experiments unavailable.")
        };
        caps.protocol = protocol;
        for row in listings {
            if offers.len() == 1024 {
                break;
            }
            row.experiment.authorize(row.id)?;
            if unavailable.contains(&(row.id, row.experiment.revision()))
                || !caps.matches(&row)
            {
                continue;
            }
            for build in row.experiment.plan.builds() {
                if caps.bases.len() >= Capabilities::BASE_LIMIT {
                    break;
                }
                if let Some(base) = sources.resolve(build, &caps.bases).await {
                    caps.bases.push(base.id.clone());
                    worker.bases.push(base);
                }
            }
            let Some(offer) = caps.offer(row) else {
                unavailable_reason.get_or_insert_with(|| "Required source version unavailable".into());
                continue;
            };
            if let Err(reason) = worker.profile.check(&offer.experiment) {
                if participant.is_some() {
                    unavailable_reason.get_or_insert_with(|| reason.to_string());
                } else {
                    blocked.insert(offer.id, reason.to_string());
                    estimates.insert(offer.id, (0, 0, false));
                    offers.push(offer);
                }
                continue;
            }
            let hints = worker.hints(&offer.experiment)?;
            let completed = Checkpoint::new(
                &browser.id(),
                offer.id,
                &offer.experiment,
                &caps.hardware,
                &worker,
            )?
            .completed(&offer.experiment);
            let estimate = locality.estimate(
                &offer,
                &hints,
                &caps.cached,
                worker.profile.nvidia,
                completed,
            );
            estimates.insert(
                offer.id,
                (
                    estimate.seconds,
                    completed,
                    estimate.cold > 0
                        && offer.experiment.settings.warm()
                        && !offer.experiment.settings.probe(),
                ),
            );
            if participant.is_some() {
                caps.schedule.push(estimate);
            }
            offers.push(offer);
        }
        if !more || offers.len() == 1024 || offset >= 16_384 {
            break;
        }
        offset += 128;
    }
    if let Some(client) = participant {
        let Response::Available(rows) = client.ask(Request::List(caps.clone())).await? else {
            anyhow::bail!("Experiments unavailable.")
        };
        let mut known: std::collections::HashMap<_, _> =
            offers.into_iter().map(|o| (o.id, o)).collect();
        offers = rows
            .into_iter()
            .filter_map(|o| known.remove(&o.id))
            .collect();
    }
    Ok(Available {
        blocked,
        unavailable_reason,
        estimates,
        worker,
        offers,
        caps,
    })
}
async fn preview(client: &Client, offer: &Offer) -> Result<Vec<String>> {
    offer.experiment.authorize(offer.id)?;
    let blobs = Download {
        client,
        experiment: offer.id,
        lease: None,
    };
    let mut patches = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for delta in &offer.deltas {
        if seen.insert(&delta.payload) {
            patches.push(source::preview(delta, &blobs.fetch(&delta.payload).await?)?);
        }
    }
    Ok(patches)
}

struct Session {
    emit: Emit,
    pauses: Vec<std::sync::mpsc::Sender<()>>,
    host: iroh::EndpointId,
    browser: Option<Client>,
    participant: Option<Client>,
    history: History,
    services: Services,
    profile: Option<String>,
    ready: Option<Available>,
    setup_failed: bool,
    active: Option<Active>,
    refreshing: Option<tokio::task::JoinHandle<Refreshed>>,
    refresh: bool,
    refresh_sources: bool,
    automatic: Option<TimeLimit>,
    failed: HashSet<(i64, String)>,
    missed: HashSet<(i64, String)>,
    consecutive_failures: u32,
    paused: bool,
    held: bool,
    resume: Option<Offer>,
    exiting: bool,
    retain: bool,
    reports: mpsc::UnboundedSender<Report>,
}

impl Session {
    async fn participate(&mut self) -> Result<Client> {
        if self.participant.is_none() {
            self.participant = Some(Client::new(self.host).await?);
        }
        Ok(self.participant.as_ref().unwrap().clone())
    }
    fn invalidate(&mut self) {
        if let Some(task) = self.refreshing.take() {
            task.abort();
        }
        self.ready = None;
        self.refresh = self.browser.is_some() || self.automatic.is_some();
    }
    async fn refresh(&mut self) -> Result<()> {
        if !self.refresh
            || self.paused
            || self.held
            || self.exiting
            || self.active.is_some()
            || self.refreshing.is_some()
        {
            return Ok(());
        }
        self.refresh = false;
        if self.participant.is_none() && self.history.has_pending(&self.host.to_string())? {
            self.participate().await?;
        }
        let participant = self.participant.clone();
        if self.browser.is_none() {
            self.browser = Some(Client::browse(self.host).await?);
        }
        let browser = self.browser.clone().context("Experiments unavailable.")?;
        let profile = self.profile.clone();
        let services = self.services.clone();
        let until = self
            .automatic
            .map(|limit| limit.deadline().unwrap_or(u64::MAX));
        let pending = if participant.is_some() {
            self.history.pending(&browser.id())?
        } else {
            Vec::new()
        };
        let unavailable = self.history.unavailable(&browser.id())?;
        let refresh_sources = std::mem::take(&mut self.refresh_sources);
        self.refreshing = Some(tokio::spawn(async move {
            let uploaded = match &participant {
                Some(client) => uploads(pending, client).await,
                None => Vec::new(),
            };
            let listing = list(
                &browser,
                participant.as_ref().filter(|_| until.is_some()),
                until,
                services,
                profile,
                unavailable,
                refresh_sources,
            )
            .await;
            Refreshed { listing, uploaded }
        }));
        Ok(())
    }
    async fn available(&mut self, result: Refreshed) -> Result<()> {
        if !result.uploaded.is_empty() {
            for (id, status) in result.uploaded {
                self.history.sent(&id, status)?;
            }
            self.history.emit(&self.emit)?;
        }
        let available = result.listing?;
        (self.emit)(Event::Available {
            offers: available
                .offers
                .iter()
                .map(|o| {
                    let (seconds, completed, preparing) = available.estimates[&o.id];
                    Listing {
                        blocked: available.blocked.get(&o.id).cloned(),
                        offer: o.clone(),
                        seconds,
                        preparing,
                        completed,
                    }
                })
                .collect(),
            gpu: available.caps.hardware.gpu.clone(),
            unavailable_reason: available.unavailable_reason.clone(),
            profile: self.profile.clone(),
        })?;
        let available = self.ready.insert(available);
        if let Some(saved) = self.resume.take() {
            let resume = available
                .offers
                .iter()
                .find(|o| {
                    o.id == saved.id
                        && serde_json::to_vec(&o.experiment).ok()
                            == serde_json::to_vec(&saved.experiment).ok()
                })
                .cloned();
            if let Some(offer) = resume.filter(|o| !available.blocked.contains_key(&o.id)) {
                return self.begin(offer).await;
            }
            if self.automatic.is_none() {
                (self.emit)(Event::Error {
                    message: "Experiment no longer available.".into(),
                })?;
            }
        }
        if self
            .automatic
            .is_some_and(|limit| limit.deadline().is_none_or(|end| end > storage::now()))
            && let Some(offer) = available
                .offers
                .iter()
                .find(|o| {
                    let key = (o.id, o.experiment.revision());
                    !available.blocked.contains_key(&o.id)
                        && !self.failed.contains(&key) && !self.missed.contains(&key)
                })
                .cloned()
        {
            self.begin(offer).await
        } else {
            (self.emit)(Event::Idle)
        }
    }
    async fn check_setup(&mut self) -> Result<String> {
        let result = sandbox::ready().await;
        self.setup_failed = result.is_err();
        (self.emit)(Event::Setup(result.as_ref().err().map(ToString::to_string)))?;
        result
    }
    async fn begin(&mut self, offer: Offer) -> Result<()> {
        ensure!(
            !offer.experiment.settings.launches_title() || crate::profile_confirmed(),
            "Confirm the title’s terms before starting a run."
        );
        let compiler = match self.check_setup().await {
            Ok(id) => id,
            Err(error) => {
                if self.automatic.is_some() {
                    self.interrupt(false, false)?;
                }
                return Err(error);
            }
        };
        let client = self.participate().await?;
        let owner = self.history.claim(&client.id())?.context("An experiment is already running.")?;
        let mut available = self.ready.take().context("Experiments unavailable.")?;
        available.worker.toolchain = compiler;
        self.invalidate();
        let _ = self.reports.send(Report {
            id: offer.id,
            tasks: None,
            progress: Progress {
                mode: offer.experiment.settings.mode(),
                stage: Stage::Reserving,
                stage_started: None,
                shaders: None,
                frames: None,
                pass: 0,
                total: 0,
                elapsed: 0,
            },
        });
        self.active = Some(start(
            owner,
            client,
            available.worker,
            self.profile.clone(),
            available.caps,
            offer,
            self.reports.clone(),
        ));
        Ok(())
    }
    fn idle(&self) -> Result<()> {
        (self.emit)(if self.paused {
            Event::Paused
        } else if self.held {
            Event::Held
        } else {
            Event::Idle
        })
    }
    async fn finish(
        &mut self,
        job: Active,
        result: Result<(Lease, Execution, Checkpoint)>,
    ) -> Result<()> {
        let retain = std::mem::take(&mut self.retain);
        self.refresh = true;
        let (lease, execution, checkpoint) = match result {
            Ok(done) => done,
            Err(error) => {
                self.missed.insert((job.id, job.offer.experiment.revision()));
                if !*job.cancel.borrow() && self.automatic.is_none() {
                    (self.emit)(Event::Error {
                        message: error.to_string(),
                    })?;
                }
                return self.idle();
            }
        };
        if execution.outcome == Outcome::Failed {
            self.failed.insert((job.id, job.offer.experiment.revision()));
            if self.automatic.is_some() {
                self.consecutive_failures += 1;
            }
        } else if execution.outcome == Outcome::Completed {
            self.consecutive_failures = 0;
        }
        let cancelled = execution.outcome == Outcome::Cancelled;
        if cancelled {
            self.history.clear(&self.host.to_string(), &lease.id)?;
        }
        if cancelled && let Some(client) = self.participant.clone() {
            let id = lease.id.clone();
            let release = tokio::spawn(async move {
                let _ = client.ask(Request::Release { lease: id }).await;
            });
            if !self.paused {
                let _ = tokio::time::timeout(Duration::from_secs(2), release).await;
            }
        }
        if !cancelled {
            self.held = false;
            self.resume = None;
        }
        if !cancelled || retain {
            let record = Record {
                lease,
                execution,
                hardware: job.hardware,
                at: storage::now(),
            };
            let review = !cancelled && record.execution.shares_images() && reviews_screenshots();
            self.history.add(&self.host.to_string(), &record, review)?;
            self.history.clear(&self.host.to_string(), &record.lease.id)?;
            if retain || record.execution.outcome == Outcome::Completed {
                checkpoint.clear();
            }
            self.history.emit(&self.emit)?;
            if self.automatic.is_some() && record.execution.gpu_failed() {
                self.automatic = None;
                (self.emit)(Event::Automatic(None))?;
                (self.emit)(Event::Error {
                    message: "Automatic runs stopped after a GPU failure.".into(),
                })?;
                return self.idle();
            }
            if self.automatic.is_some() && self.consecutive_failures >= crate::model::SESSION_FAILURE_LIMIT {
                self.automatic = None;
                (self.emit)(Event::Automatic(None))?;
                (self.emit)(Event::Error {
                    message: "Automatic runs stopped after three consecutive failures.".into(),
                })?;
                return self.idle();
            }
            if !cancelled && !self.paused && !self.held {
                if let Some(message) = record.execution.failure_message() {
                    if self.automatic.is_none() {
                        (self.emit)(Event::Error {
                            message: message.into(),
                        })?;
                    }
                    return self.idle();
                }
                if review {
                    return self.idle();
                }
                let progress = Progress {
                    mode: record.lease.offer.experiment.settings.mode(),
                    stage: Stage::Uploading,
                    stage_started: None,
                    shaders: None,
                    frames: None,
                    pass: 0,
                    total: 0,
                    elapsed: job.started.elapsed().as_secs(),
                };
                return (self.emit)(Event::Progress {
                    id: job.id,
                    device: record.lease.offer.experiment.settings.scenario
                        == crate::model::Scenario::Device,
                    tasks: None,
                    title: record.lease.offer.experiment.title.clone(),
                    progress,
                });
            }
        }
        self.idle()
    }
    fn interrupt(&mut self, stop: bool, pause: bool) -> Result<()> {
        self.paused |= pause;
        self.retain |= stop && self.active.is_some();
        self.invalidate();
        if !pause || self.exiting {
            self.held = false;
            self.resume = None;
            self.automatic = None;
            (self.emit)(Event::Automatic(None))?;
        }
        if let Some(job) = &self.active {
            let _ = job.cancel.send(true);
        } else {
            self.idle()?;
        }
        if !self.exiting
            && let Some(client) = self.participant.clone()
        {
            tokio::spawn(async move {
                let _ = client.ask(Request::Offline).await;
            });
        }
        Ok(())
    }
    async fn command(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Exit => {
                self.exiting = true;
                self.interrupt(false, true)?;
            }
            Command::Hold => {
                if let Some(job) = &self.active {
                    self.resume = Some(job.offer.clone());
                    self.held = true;
                    self.invalidate();
                    if let Some(job) = &self.active {
                        let _ = job.cancel.send(true);
                    }
                } else {
                    self.idle()?;
                }
            }
            Command::Continue if self.held => {
                self.held = false;
                self.invalidate();
                self.idle()?;
            }
            Command::Continue => (),
            Command::Pause(ack) => {
                self.pauses.push(ack);
                if let Some(job) = &self.active {
                    self.resume = Some(job.offer.clone());
                }
                self.interrupt(false, true)?;
            }
            Command::Stop => self.interrupt(true, false)?,
            Command::Resume => {
                self.paused = false;
                self.refresh = self.browser.is_some() || self.automatic.is_some();
                self.idle()?;
            }
            Command::Refresh { profile } => {
                self.refresh_sources = true;
                self.profile = profile;
                self.invalidate();
                self.refresh = true;
                if self.setup_failed {
                    let _ = self.check_setup().await;
                } else {
                    let blocker = crate::display::Display::open().err().map(|e| e.to_string());
                    (self.emit)(Event::Setup(blocker))?;
                }
            }
            Command::Detail(id) => {
                let row = self.history.detail(&id);
                (self.emit)(Event::Detail { id, row })?;
            }
            Command::Review { id, send } => {
                if self.history.review(&id, send)? {
                    self.history.emit(&self.emit)?;
                    if send {
                        self.refresh = true;
                    } else if let Ok(client) = self.participate().await {
                        let lease = id.clone();
                        tokio::spawn(async move {
                            let _ = client.ask(Request::Release { lease }).await;
                        });
                    }
                }
                let row = self.history.detail(&id);
                (self.emit)(Event::Detail { id, row })?;
            }
            Command::Preview { id } => {
                let offer = self
                    .ready
                    .as_ref()
                    .and_then(|a| a.offers.iter().find(|o| o.id == id));
                let Some((offer, client)) = offer.cloned().zip(self.browser.clone()) else {
                    return (self.emit)(Event::Preview {
                        id,
                        patches: Err(anyhow::anyhow!("Experiment no longer available.")),
                    });
                };
                let emit = self.emit.clone();
                tokio::spawn(async move {
                    let patches = preview(&client, &offer).await;
                    let _ = emit(Event::Preview { id, patches });
                });
            }
            Command::Run { id } => {
                ensure!(
                    !self.paused && !self.held && self.active.is_none(),
                    "Another activity is running."
                );
                if let Some(reason) = self.ready.as_ref().and_then(|a| a.blocked.get(&id)) {
                    anyhow::bail!("{reason}");
                }
                let offer = self
                    .ready
                    .as_ref()
                    .and_then(|a| a.offers.iter().find(|o| o.id == id))
                    .context("Experiment no longer available.")?
                    .clone();
                self.begin(offer).await?;
            }
            Command::Automatic { seconds, profile } => {
                ensure!(
                    !self.paused
                        && !self.held
                        && self.active.is_none()
                        && seconds.is_none_or(|s| (60..=43_200).contains(&s)),
                    "Invalid automatic run duration."
                );
                self.check_setup().await?;
                self.profile = profile;
                self.participate().await?;
                self.refresh_sources = true;
                self.automatic = Some(match seconds {
                    Some(s) => TimeLimit::Until(storage::now() + s),
                    None => TimeLimit::Unlimited,
                });
                self.failed.clear();
                self.missed.clear();
                self.consecutive_failures = 0;
                (self.emit)(Event::Automatic(self.automatic))?;
                self.invalidate();
            }
        }
        Ok(())
    }
}

pub struct Handle(mpsc::UnboundedSender<Command>);
impl Handle {
    pub fn send(&self, c: Command) {
        let _ = self.0.send(c);
    }
    pub fn stop_for_play(&self) {
        let (ack, wait) = std::sync::mpsc::channel();
        self.send(Command::Pause(ack));
        let _ = wait.recv();
    }
    pub fn resume(&self) {
        self.send(Command::Resume);
    }
    pub fn close(&self) {
        self.send(Command::Exit);
    }
    pub fn start(
        services: Services,
        profile: Option<String>,
        notify: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self> {
        let host = crate::official()?;
        let (tx, input) = mpsc::unbounded_channel();
        let emit: Emit = Arc::new(move |event| {
            notify(event);
            Ok(())
        });
        std::thread::Builder::new()
            .name("experiments".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(3)
                    .enable_all()
                    .build()
                    .map_err(anyhow::Error::from)
                    .and_then(|runtime| {
                        runtime.block_on(run(host, services, profile, input, emit.clone()))
                    });
                if let Err(e) = result {
                    let _ = emit(Event::Closed(e.to_string()));
                }
            })?;
        Ok(Self(tx))
    }
}
async fn run(
    host: iroh::EndpointId,
    services: Services,
    profile: Option<String>,
    mut input: mpsc::UnboundedReceiver<Command>,
    emit: Emit,
) -> Result<()> {
    let history = History::open()?;
    history.claim(&host.to_string())?;
    history.emit(&emit)?;
    let (reports, mut progress_events) = mpsc::unbounded_channel();
    let mut session = Session {
        host,
        browser: None,
        participant: None,
        history,
        services,
        emit: emit.clone(),
        pauses: Vec::new(),
        profile,
        ready: None,
        setup_failed: false,
        active: None,
        refreshing: None,
        refresh: false,
        refresh_sources: false,
        automatic: None,
        failed: HashSet::new(),
        missed: HashSet::new(),
        consecutive_failures: 0,
        paused: false,
        held: false,
        resume: None,
        exiting: false,
        retain: false,
        reports,
    };
    if session.history.has_pending(&host.to_string())? {
        session.refresh = true;
    }
    let period = Duration::from_secs(20);
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    while !session.exiting || session.active.is_some() {
        let deadline = session
            .automatic
            .and_then(TimeLimit::deadline)
            .map(|end| Duration::from_secs(end.saturating_sub(storage::now())));
        let result: Result<()> = async {
            if deadline == Some(Duration::ZERO) { session.interrupt(false,false)?; }
            session.refresh().await?;
            tokio::select! { biased;
                _ = async {tokio::time::interval_at(tokio::time::Instant::now()+deadline.unwrap(),period).tick().await}, if deadline.is_some() && session.automatic.is_some()=>session.interrupt(false,false)?,
                c = input.recv(), if !session.exiting => {
                    let command = c.unwrap_or(Command::Exit);
                    let starting = matches!(command, Command::Run { .. } | Command::Automatic { .. });
                    let result = session.command(command).await;
                    if starting {
                        emit(Event::StartResult(result))?;
                    } else {
                        result?;
                    }
                }
                event = progress_events.recv() => {
                    if let Some(report) = event && let Some(active) = &session.active && report.id == active.id {
                        let device = active.offer.experiment.settings.scenario == crate::model::Scenario::Device;
                        emit(Event::Progress { id: active.id, device, title: active.offer.experiment.title.clone(), progress: report.progress, tasks: report.tasks })?;
                    }
                },
                result = async { (&mut session.active.as_mut().unwrap().task).await }, if session.active.is_some() => {
                    let job = session.active.take().unwrap();
                    session.finish(job,result.unwrap_or_else(|e| Err(e.into()))).await?;
                },
                _ = tick.tick(), if session.participant.is_some() && !session.exiting => { session.missed.clear(); session.refresh = !session.paused && (session.automatic.is_some() || session.history.has_pending(&session.host.to_string())?); },
                result = async { session.refreshing.as_mut().unwrap().await }, if session.refreshing.is_some() => {
                    session.refreshing = None;
                    session.available(result?).await?;
                }
            }
            Ok(())
        }.await;
        if let Err(e) = result {
            emit(Event::Error {
                message: e.to_string(),
            })?;
            if session.active.is_none() {
                session.idle()?;
            }
        }
        if session.active.is_none() {
            for ack in session.pauses.drain(..) {
                let _ = ack.send(());
            }
        }
    }
    if let Some(client) = session.participant {
        let _ = tokio::time::timeout(Duration::from_secs(2), client.ask(Request::Offline)).await;
    }
    Ok(())
}
