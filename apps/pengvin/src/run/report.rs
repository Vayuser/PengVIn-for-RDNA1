use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use pengvin_probe::Mutex;
use serde::{Deserialize, Serialize};

use super::bench::Benched;
use super::scene::Scened;
use super::channel::Progress;
use super::failure::Failure;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Exited,
    Failed,
    Killed,
    Interrupted,
    DeviceLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Shaders,
    Title,
    Warmup,
    Measured,
    Cooldown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Started,
    Finished,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Started {
        run: String,
        profile: Option<String>,
        log: PathBuf,
    },
    SessionStarted {
        session_id: String,
        profile: Option<String>,
        log: PathBuf,
    },
    #[serde(rename = "started")]
    BenchmarkStarted {
        run: String,
    },
    Note {
        text: String,
    },
    Phase {
        phase: Phase,
        state: Stage,
        code: Option<i32>,
    },
    Shaders(Progress),
    Building {
        what: &'static str,
        done: u64,
        total: u64,
    },
    Bench(Benched),
    Scene(Scened),
    Ended {
        code: i32,
        outcome: Outcome,
        record: PathBuf,
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        xids: Vec<super::record::Xid>,
    },
    #[serde(rename = "ended")]
    BenchmarkEnded {
        run: String,
        code: u8,
        status: crate::benchmark::cli::Status,
        verdict: crate::benchmark::Verdict,
        path: Option<PathBuf>,
    },
    Refused {
        kind: &'static str,
        code: u8,
        message: String,
    },
}

impl Event {
    pub fn refused(failure: &Failure) -> Self {
        Self::Refused {
            kind: failure.kind(),
            code: failure.code(),
            message: failure.message().to_owned(),
        }
    }
}

pub enum Said {
    Installing(String),
    Event(Event),
    Output(Vec<u8>),
}

enum Sink {
    Terminal { tty: bool, line_open: Mutex<bool> },
    Json,
    Listener(Box<dyn Fn(Said) + Send + Sync>),
    #[cfg(test)]
    Recorded(Mutex<Vec<serde_json::Value>>),
}

pub struct Reporter {
    sink: Sink,
}

impl Reporter {
    pub fn new(json: bool) -> Self {
        let sink = if json {
            Sink::Json
        } else {
            Sink::Terminal {
                tty: std::io::stdout().is_terminal(),
                line_open: Mutex::new(false),
            }
        };
        Self { sink }
    }

    pub fn to(listener: impl Fn(Said) + Send + Sync + 'static) -> Self {
        Self {
            sink: Sink::Listener(Box::new(listener)),
        }
    }

    #[cfg(test)]
    pub(crate) fn recording() -> Self {
        Self {
            sink: Sink::Recorded(Mutex::new(Vec::new())),
        }
    }

    #[cfg(test)]
    pub(crate) fn take_recorded(&self) -> Vec<serde_json::Value> {
        let Sink::Recorded(recorded) = &self.sink else {
            panic!("this reporter does not record");
        };
        std::mem::take(&mut *recorded.lock().unwrap())
    }

    pub fn terminal(&self) -> bool {
        matches!(self.sink, Sink::Terminal { tty: true, .. })
    }

    pub fn listens(&self) -> bool {
        matches!(self.sink, Sink::Listener(_))
    }

    pub fn installing(&self, stage: &str) {
        match &self.sink {
            Sink::Listener(listener) => listener(Said::Installing(stage.to_owned())),
            _ => self.note(stage),
        }
    }

    pub fn note(&self, text: &str) {
        self.event(Event::Note { text: text.to_owned() });
    }

    pub fn refused(&self, failures: &[Failure]) {
        for failure in failures {
            self.event(Event::refused(failure));
        }
    }

    pub fn evidence(&self, events: &[crate::benchmark::Event]) {
        if !matches!(self.sink, Sink::Json) {
            return;
        }
        let mut out = std::io::stdout().lock();
        for event in events {
            write_json(&mut out, event);
        }
        let _ = out.flush();
    }

    pub fn event(&self, event: Event) {
        let (tty, line_open) = match &self.sink {
            Sink::Listener(listener) => return listener(Said::Event(event)),
            #[cfg(test)]
            Sink::Recorded(recorded) => {
                recorded
                    .lock()
                    .unwrap()
                    .push(serde_json::to_value(&event).unwrap());
                return;
            }
            Sink::Json => {
                let mut out = std::io::stdout().lock();
                write_json(&mut out, &event);
                let _ = out.flush();
                return;
            }
            Sink::Terminal { tty, line_open } => (*tty, line_open),
        };
        let mut open = line_open.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = std::io::stdout().lock();
        let progress = match &event {
            Event::Shaders(p) => Some((
                format!(
                    "shaders: {}/{} ({}%), {} compiled, {} cached, {} failed, {}s",
                    p.done,
                    p.total,
                    (p.done * 100).checked_div(p.total).unwrap_or(100),
                    p.compiled,
                    p.cached,
                    p.failed,
                    p.seconds
                ),
                true,
            )),
            Event::Building { what, done, total } => Some((format!("{what}: building {done}/{total}"), false)),
            _ => None,
        };
        if let Some((line, piped)) = progress {
            if tty {
                let _ = write!(out, "\r\x1b[K{line}");
                *open = true;
            } else if piped {
                let _ = writeln!(out, "{line}");
            }
            let _ = out.flush();
            return;
        }
        if std::mem::take(&mut *open) {
            let _ = writeln!(out);
        }
        match event {
            Event::Started { run, profile, log } => {
                let profile = profile.map_or_else(String::new, |name| format!(", profile {name}"));
                let _ = writeln!(out, "run {run}{profile}, log {}", log.display());
            }
            Event::SessionStarted {
                session_id,
                profile,
                log,
            } => {
                let profile = profile.map_or_else(String::new, |name| format!(", profile {name}"));
                let _ = writeln!(
                    out,
                    "benchmark session {session_id}{profile}, log {}",
                    log.display()
                );
            }
            Event::BenchmarkStarted { run } => {
                let _ = writeln!(out, "benchmark {run} started");
            }
            Event::Note { text } => {
                let _ = writeln!(out, "{text}");
            }
            Event::Bench(benched) => {
                let _ = writeln!(out, "{benched}");
            }
            Event::Scene(scened) => {
                let _ = writeln!(out, "{scened}");
            }
            Event::Ended { record, xids, .. } => {
                let _ = writeln!(out, "run record: {}", record.display());
                for xid in xids {
                    let _ = writeln!(out, "{xid}");
                }
            }
            Event::BenchmarkEnded {
                run,
                status,
                verdict,
                path,
                ..
            } => {
                if let Some(path) = path {
                    let _ = writeln!(
                        out,
                        "benchmark {run} {status}: {verdict:?}, report {}",
                        path.display()
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "benchmark {run} {status}: {verdict:?}, report unavailable"
                    );
                }
            }
            Event::Refused { message, .. } => {
                drop(out);
                eprintln!("pengvin: {message}");
                return;
            }
            Event::Phase { .. } | Event::Shaders(_) | Event::Building { .. } => {}
        }
        let _ = out.flush();
    }

    pub fn output(&self, bytes: &[u8]) {
        let line_open = match &self.sink {
            Sink::Listener(listener) => return listener(Said::Output(bytes.to_vec())),
            Sink::Json => return,
            #[cfg(test)]
            Sink::Recorded(_) => return,
            Sink::Terminal { line_open, .. } => line_open,
        };
        let mut open = line_open.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = std::io::stdout().lock();
        if std::mem::take(&mut *open) {
            let _ = out.write_all(b"\r\x1b[K");
        }
        let _ = out.write_all(bytes);
        let _ = out.flush();
    }

    pub fn detail(&self, line: &str) {
        if let Sink::Listener(listener) = &self.sink {
            listener(Said::Output(format!("{line}\n").into_bytes()));
        }
    }
}

fn write_json(out: &mut impl Write, value: &impl Serialize) {
    if let Ok(line) = serde_json::to_string(value) {
        let _ = writeln!(out, "{line}");
    }
}
