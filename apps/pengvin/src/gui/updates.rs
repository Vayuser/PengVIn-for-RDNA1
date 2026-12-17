use std::time::{Duration, Instant};

use pengvin_gui::slint::{ComponentHandle, TimerMode};
use pengvin_gui::{App as Ui, UpdateProgress, UpdateStage};

use super::App;
use super::logs::Output;
use super::view::s;
use crate::run::failure::Failure;

impl App {
    pub(super) fn start_update(&self) {
        let app = self.app();
        app.set_update_progress(UpdateProgress {
            detail: s("Looking for the latest signed release"),
            ..Default::default()
        });
        app.set_update_message(s(""));
        app.set_update_error(s(""));
        app.set_update_elapsed(s("0:00 elapsed"));
        let start = Instant::now();
        let window = self.ui.as_weak();
        self.update_timer
            .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                if let Some(window) = window.upgrade() {
                    let seconds = start.elapsed().as_secs();
                    window.global::<Ui>().set_update_elapsed(s(format!(
                        "{}:{:02} elapsed",
                        seconds / 60,
                        seconds % 60
                    )));
                }
            });
    }
}

fn build_tasks(line: &str) -> Option<(u32, u32, &str)> {
    let (_, progress) = line.strip_prefix("Building [")?.split_once(']')?;
    let (counts, tasks) = progress.trim().split_once(':')?;
    let (done, total) = counts.split_once('/')?;
    let (done, total) = (done.parse().ok()?, total.parse().ok()?);
    (total > 0 && done <= total).then_some((done, total, tasks.trim()))
}

pub(super) fn keep_line(app: &Ui<'_>, line: &str) -> bool {
    let line = line.trim();
    let mut progress = app.get_update_progress();
    if let Some(event) = line.strip_prefix("::pengvin::") {
        let (event, value) = event.split_once(' ').unwrap_or((event, ""));
        let (stage, job, detail) = match event {
            "clone" => (
                UpdateStage::Sync,
                "Syncing with Radicle",
                "Downloading the source",
            ),
            "sync" => (
                UpdateStage::Sync,
                "Syncing with Radicle",
                "Fetching the latest signed release",
            ),
            "waiting" => {
                app.set_job(s("Finding a Radicle seed"));
                progress.detail = match value.split_once(' ') {
                    Some((retry, limit)) => s(format!("Retry {retry} of {limit}")),
                    None => s("Waiting for a connection"),
                };
                app.set_update_progress(progress);
                return false;
            }
            "verify" => {
                progress.target = s(value);
                (
                    UpdateStage::Verify,
                    "Verifying the release",
                    "Checking the signed source and local changes",
                )
            }
            "build" => (
                UpdateStage::Build,
                "Building PengVIn",
                "Preparing the local build",
            ),
            "install" => (
                UpdateStage::Install,
                "Installing PengVIn",
                "Switching to the new build",
            ),
            "confirm" => (
                UpdateStage::Install,
                "Checking the installation",
                "Matching the installed build to the signed release",
            ),
            _ => return false,
        };
        app.set_job(s(job));
        app.set_job_progress(0.0);
        progress.stage = stage;
        progress.detail = s(detail);
        progress.count = s("");
        app.set_update_progress(progress);
        return false;
    }
    if progress.stage != UpdateStage::Build {
        return true;
    }
    if let Some((done, total, tasks)) = build_tasks(line) {
        app.set_job_progress(done as f32 / total as f32);
        progress.count = s(format!("{done} of {total} tasks"));
        progress.detail = match tasks {
            "pengvin(bin)" => s("Compiling the launcher"),
            "" => s("Finishing the build"),
            _ => s(format!("Compiling {tasks}")),
        };
        app.set_update_progress(progress);
        return false;
    }
    if let Some(task) = line
        .strip_prefix("Compiling ")
        .and_then(|rest| rest.split_whitespace().next())
    {
        progress.detail = s(format!("Compiling {task}"));
    } else if line.starts_with("Downloading ")
        || line.starts_with("Updating ")
        || line.starts_with("Blocking ")
    {
        progress.detail = s(line);
    } else {
        return !line.is_empty();
    }
    app.set_update_progress(progress);
    true
}

pub(super) fn failure(app: &Ui<'_>, output: &Output, failure: &Failure) {
    let (title, detail) = match failure {
        Failure::Requirement(_) => ("Missing update requirements", None),
        Failure::Fetch(_) => ("Couldn’t fetch the release", None),
        Failure::Source(_) => ("Couldn’t update the source", None),
        Failure::Build(_) if app.get_update_progress().stage == UpdateStage::Build => {
            let error = output
                .lines()
                .map(|line| line.text.trim())
                .find(|line| line.starts_with("error:") || line.starts_with("error["));
            ("Build failed", error)
        }
        Failure::Build(_) => ("Installation failed", None),
        _ => ("Update failed", Some(failure.message())),
    };
    let detail = detail
        .or_else(|| output.lines().next_back().map(|line| line.text.trim()))
        .unwrap_or(failure.message());
    app.set_update_message(s(title));
    app.set_update_error(s(detail.strip_prefix("error: ").unwrap_or(detail)));
}
