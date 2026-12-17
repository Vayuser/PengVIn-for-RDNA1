pub mod ask;
mod logs;
mod notices;
mod view;

use std::cell::RefCell;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pengvin_core::logging::Line;
use pengvin_gui::slint::{self, CloseRequestResponse, ComponentHandle, Model, ModelRc, VecModel};
use pengvin_gui::{Activity as Shown, App as Ui, AppWindow, Component, LogItem, Page, SettingItem, StepState};

use crate::install::{self, Updated};
use crate::run::failure::Failure;
use crate::run::{self, Asked, Event, Phase, Reporter, Said, Stage, child};
use crate::settings;
use crate::setup::{self, Step};
use logs::Output;
use notices::{Check, Notices};
use view::{Snapshot, s, short, strings};

#[derive(clap::Args)]
pub struct Args {
    /// Open on this [profile.NAME] of the config file.
    #[arg(short, long, value_name = "NAME")]
    profile: Option<String>,
    #[arg(long, hide = true, value_name = "DIR")]
    screenshot: Option<PathBuf>,
    #[arg(long, hide = true, value_name = "NAME")]
    group: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activity {
    Idle,
    Playing,
    SettingUp(Step),
    Updating,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Opened {
    None,
    Live,
    File(PathBuf),
}

enum Done {
    Played,
    SetUp(Step, Result<(), Failure>),
    Updated(Result<Updated, Failure>),
    Panicked,
}

struct State {
    profile: Option<String>,
    snapshot: Option<Snapshot>,
    reading: u64,
    activity: Activity,
    output: Output,
    progress: f32,
    failed: Option<(Step, String)>,
    group: String,
    diagnostics: bool,
    files: Vec<logs::File>,
    opened: Opened,
    lines: Vec<Line>,
    level: usize,
    notices: Notices,
    closing: bool,
}

#[derive(Default)]
struct Feed {
    said: Mutex<Vec<Said>>,
    pending: AtomicBool,
}

struct App {
    ui: AppWindow,
    state: RefCell<State>,
    feed: Arc<Feed>,
    settings: Rc<VecModel<SettingItem>>,
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

fn post(work: impl FnOnce(&App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = APP.with(|app| app.borrow().clone()) {
            work(&app);
        }
    });
}

fn work(job: impl FnOnce() -> Done + Send + 'static) {
    std::thread::spawn(move || {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).unwrap_or(Done::Panicked);
        let (stopped, signalled) = (child::stopped(), child::signalled());
        post(move |app| app.finished(done, stopped, signalled));
    });
}

fn reporter(feed: &Arc<Feed>) -> Reporter {
    let feed = feed.clone();
    Reporter::to(move |said| {
        feed.said.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(said);
        if !feed.pending.swap(true, Ordering::SeqCst) {
            post(App::drain);
        }
    })
}

fn open(path: &str) {
    let _ = std::process::Command::new("xdg-open")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn first_line(failure: &Failure) -> String {
    failure.message().lines().next().unwrap_or_default().to_owned()
}

impl App {
    fn app(&self) -> Ui<'_> {
        self.ui.global::<Ui>()
    }

    fn refresh(&self) {
        let (id, profile) = {
            let mut state = self.state.borrow_mut();
            state.reading += 1;
            (state.reading, state.profile.clone())
        };
        std::thread::spawn(move || {
            let snapshot = Snapshot::read(profile);
            post(move |app| app.loaded(id, snapshot));
        });
    }

    fn loaded(&self, id: u64, snapshot: Snapshot) {
        {
            let mut state = self.state.borrow_mut();
            if id != state.reading {
                return;
            }
            state.snapshot = Some(snapshot);
        }
        self.fill();
    }

    fn fill(&self) {
        let app = self.app();
        {
            let state = self.state.borrow();
            let Some(snapshot) = &state.snapshot else { return };
            let profile = snapshot.profile.as_deref();
            app.set_profile(s(profile.unwrap_or("default")));
            app.set_default_profile(profile.is_none());
            app.set_config_shown(s(short(&snapshot.file())));
            app.set_config_path(s(snapshot.file().to_string_lossy()));
            app.set_profiles(view::model(view::profiles(snapshot)));
            app.set_checks(view::model(view::checks(snapshot)));
            app.set_ready(snapshot.loaded.as_ref().is_ok_and(|loaded| loaded.plan.is_ok()));
            app.set_headline(s(view::headline(snapshot)));
            app.set_subline(s(view::subline(snapshot)));
            app.set_command(s(match profile {
                Some(profile) => format!("pengvin run --profile {profile}"),
                None => "pengvin run".to_owned(),
            }));
            let last = snapshot.loaded.as_ref().ok().and_then(|loaded| loaded.last.as_ref());
            app.set_has_last(last.is_some());
            if let Some(last) = last {
                let (title, detail, bad) = view::last(last);
                app.set_last_title(s(title));
                app.set_last_detail(s(detail));
                app.set_last_bad(bad);
            }
            app.set_places(view::model(view::places(snapshot)));
            app.set_overrides(view::model(view::overrides(snapshot)));
            app.set_settings_place(s(view::settings_place(snapshot)));
            app.set_installed(s(view::installed(snapshot)));
            app.set_running(s(view::running()));
            app.set_managed(snapshot.managed);
            app.set_unmanaged(s(view::unmanaged()));
            app.set_runs_installed(snapshot.runs_installed);
            app.set_restart_offered(snapshot.installed.is_some() && !snapshot.runs_installed);
        }
        self.fill_steps();
        self.fill_settings();
        self.fill_logs();
        self.fill_notices();
    }

    fn fill_steps(&self) {
        let state = self.state.borrow();
        let Some(Ok(loaded)) = state.snapshot.as_ref().map(|snapshot| &snapshot.loaded) else {
            return self.app().set_steps(view::model(Vec::new()));
        };
        let steps = loaded
            .components
            .iter()
            .map(|status| {
                let mut step = view::step(status);
                if state.activity == Activity::SettingUp(status.step) {
                    step.state = StepState::Running;
                    step.meta = s("working");
                    step.progress = state.progress;
                } else if let Some((_, why)) = state.failed.as_ref().filter(|(failed, _)| *failed == status.step) {
                    step.state = StepState::Failed;
                    step.meta = s(why);
                }
                step
            })
            .collect();
        self.app().set_steps(view::model(steps));
    }

    fn fill_settings(&self) {
        let app = self.app();
        let mut state = self.state.borrow_mut();
        let Some(snapshot) = &state.snapshot else { return };
        let groups = snapshot.groups(state.diagnostics);
        let group = if groups.contains(&state.group.as_str()) {
            state.group.clone()
        } else {
            groups.first().copied().unwrap_or_default().to_owned()
        };
        let own = snapshot.own();
        let items: Vec<SettingItem> = snapshot
            .loaded
            .iter()
            .flat_map(|loaded| &loaded.entries)
            .filter(|entry| entry.group == group)
            .map(|entry| view::setting(entry, &own))
            .collect();
        let same = items.len() == self.settings.row_count()
            && items.iter().zip(self.settings.iter()).all(|(new, old)| new.key == old.key);
        if same {
            for (row, item) in items.into_iter().enumerate() {
                self.settings.set_row_data(row, item);
            }
        } else {
            self.settings.set_vec(items);
        }
        app.set_groups(strings(groups));
        app.set_group(s(&group));
        app.set_show_diagnostics(state.diagnostics);
        state.group = group;
    }

    fn fill_logs(&self) {
        let app = self.app();
        {
            let mut state = self.state.borrow_mut();
            let folder = state
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.loaded.as_ref().ok())
                .map(|loaded| loaded.resolved.settings.paths.logs.to_path_buf());
            state.files = folder.as_deref().map(logs::list).unwrap_or_default();
            let playing = state.activity == Activity::Playing;
            let valid = match &state.opened {
                Opened::None => false,
                Opened::Live => playing,
                Opened::File(path) => state.files.iter().any(|file| file.path == *path),
            };
            if !valid {
                let logs = state.files.iter().find(|file| file.path.extension().is_some_and(|kind| kind == "log"));
                state.opened = logs.or(state.files.first()).map_or(Opened::None, |file| Opened::File(file.path.clone()));
            }
            state.lines = match &state.opened {
                Opened::File(path) => logs::tail(path),
                Opened::None | Opened::Live => Vec::new(),
            };
            let live = playing.then(view::live_item);
            let items: Vec<LogItem> = live.into_iter().chain(state.files.iter().map(view::log_item)).collect();
            app.set_logs(view::model(items));
            app.set_logs_folder(s(folder.map(|folder| folder.to_string_lossy().into_owned()).unwrap_or_default()));
        }
        self.show_log();
    }

    fn show_log(&self) {
        let app = self.app();
        let state = self.state.borrow();
        let query = app.get_log_query();
        let level = logs::LEVELS[state.level].1;
        let (item, lines) = match &state.opened {
            Opened::None => (LogItem::default(), Vec::new()),
            Opened::Live => (view::live_item(), logs::shown(state.output.lines(), &query, level)),
            Opened::File(path) => {
                let item = state.files.iter().find(|file| file.path == *path).map(view::log_item);
                (item.unwrap_or_default(), logs::shown(state.lines.iter(), &query, level))
            }
        };
        app.set_log(item);
        app.set_log_level(state.level as i32);
        app.set_log_lines(strings(lines));
    }

    fn show_output(&self) {
        let app = self.app();
        match app.get_page() {
            Page::Setup | Page::Updates => {
                let state = self.state.borrow();
                app.set_output(strings(logs::shown(state.output.lines(), "", None)));
            }
            Page::Logs if self.state.borrow().opened == Opened::Live => self.show_log(),
            _ => {}
        }
    }

    fn fill_notices(&self) {
        let app = self.app();
        let state = self.state.borrow();
        app.set_notify_updates(state.notices.enabled);
        app.set_update_offer(s(state.notices.offer()));
        app.set_update_check(s(state.notices.status()));
    }

    fn show_activity(&self) {
        let app = self.app();
        let activity = self.state.borrow().activity;
        let (shown, job, name) = match activity {
            Activity::Idle => (Shown::Idle, "", app.get_output_name().to_string()),
            Activity::Playing => (Shown::Playing, "Starting…", "pengvin run".to_owned()),
            Activity::SettingUp(Step::Mesa) => (Shown::SettingUp, "Setting up patched RADV", "pengvin setup mesa".to_owned()),
            Activity::SettingUp(Step::Fsr4) => (Shown::SettingUp, "Setting up FSR 4", "pengvin setup fsr4".to_owned()),
            Activity::Updating => (Shown::Updating, "Updating", "pengvin update".to_owned()),
        };
        app.set_activity(shown);
        app.set_job(s(job));
        app.set_job_progress(0.0);
        app.set_output_name(s(name));
    }

    fn check_updates(&self) {
        {
            let mut state = self.state.borrow_mut();
            if !state.notices.enabled || !install::managed() {
                return;
            }
            state.notices.check = Check::Checking;
        }
        self.fill_notices();
        std::thread::spawn(|| {
            let found = install::available();
            post(move |app| {
                app.state.borrow_mut().notices.check = match found {
                    Ok(Some(commit)) => Check::Available(format!("Commit {commit}")),
                    Ok(None) => Check::Idle,
                    Err(failure) => Check::Failed(first_line(&failure)),
                };
                app.fill_notices();
            });
        });
    }

    fn start(&self, activity: Activity) {
        let profile = {
            let mut state = self.state.borrow_mut();
            if state.activity != Activity::Idle {
                return;
            }
            state.activity = activity;
            state.output.clear();
            state.progress = 0.0;
            state.failed = None;
            if activity == Activity::Playing {
                state.opened = Opened::Live;
            }
            state.profile.clone()
        };
        let app = self.app();
        app.set_message(s(""));
        app.set_update_message(s(""));
        app.set_output(strings([""; 0]));
        self.show_activity();
        self.fill_steps();
        self.fill_logs();
        let reporter = reporter(&self.feed);
        match activity {
            Activity::Idle => {}
            Activity::Playing => work(move || {
                let _ = run::play(profile, &reporter);
                Done::Played
            }),
            Activity::SettingUp(step) => {
                app.set_page(Page::Setup);
                work(move || {
                    let _watch = child::watch();
                    let asked = Asked {
                        file: None,
                        profile,
                        flags: Vec::new(),
                    };
                    let result = asked
                        .resolve()
                        .and_then(|resolved| setup::install(&resolved, &[step], "pengvin gui", &reporter));
                    Done::SetUp(step, result)
                });
            }
            Activity::Updating => {
                app.set_page(Page::Updates);
                work(move || {
                    let _watch = child::watch();
                    Done::Updated(install::update(&reporter))
                });
            }
        }
    }

    fn drain(&self) {
        self.feed.pending.store(false, Ordering::SeqCst);
        let said = std::mem::take(&mut *self.feed.said.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
        if said.is_empty() {
            return;
        }
        let mut stepped = false;
        {
            let app = self.app();
            let mut state = self.state.borrow_mut();
            for said in said {
                match said {
                    Said::Output(bytes) => state.output.bytes(&bytes),
                    Said::Event(Event::Started { run, log, .. }) => {
                        state.output.line(&format!("run {run}, log {}", short(&log)));
                    }
                    Said::Event(Event::Note { text }) => state.output.line(&text),
                    Said::Event(Event::Phase { phase, state: stage, .. }) => {
                        app.set_job(s(match (phase, stage) {
                            (Phase::Shaders, Stage::Started) => "Compiling shaders…",
                            (Phase::Title, Stage::Started) => "Playing",
                            (_, Stage::Finished) => "Finishing…",
                        }));
                        app.set_job_progress(0.0);
                    }
                    Said::Event(Event::Shaders(progress)) => {
                        app.set_job_progress(progress.done as f32 / progress.total.max(1) as f32);
                    }
                    Said::Event(Event::Building { done, total, .. }) => {
                        state.progress = done as f32 / total.max(1) as f32;
                        app.set_job_progress(state.progress);
                        stepped = true;
                    }
                    Said::Event(Event::Bench(benched)) => state.output.line(&benched.to_string()),
                    Said::Event(Event::Ended { code, outcome, record }) => {
                        let outcome = pengvin_core::config::name(&outcome);
                        state.output.line(&format!("ended: {outcome} (exit {code}), record {}", short(&record)));
                    }
                    Said::Event(Event::Refused { message, .. }) => {
                        state.output.line(&format!("pengvin: {message}"));
                        app.set_message(s(message));
                    }
                }
            }
        }
        if stepped {
            self.fill_steps();
        }
        self.show_output();
    }

    fn finished(&self, done: Done, stopped: bool, signalled: bool) {
        self.drain();
        let app = self.app();
        let closing = {
            let mut state = self.state.borrow_mut();
            state.activity = Activity::Idle;
            state.progress = 0.0;
            match done {
                Done::Played | Done::SetUp(_, Ok(())) => {}
                Done::SetUp(_, Err(_)) if stopped => state.output.line("cancelled"),
                Done::SetUp(step, Err(failure)) => {
                    state.output.line(&format!("pengvin: {failure}"));
                    state.failed = Some((step, first_line(&failure)));
                    app.set_message(s(first_line(&failure)));
                }
                Done::Updated(Ok(Updated::To(commit))) => {
                    state.notices.check = Check::Idle;
                    app.set_update_message(s(format!("Commit {commit} is installed. This window still runs the one before.")));
                }
                Done::Updated(Ok(Updated::Already(commit))) => {
                    state.notices.check = Check::Idle;
                    app.set_update_message(s(format!("Commit {commit} is the newest, and it is installed.")));
                }
                Done::Updated(Err(_)) if stopped => app.set_update_message(s("The update was cancelled. What is installed is unchanged.")),
                Done::Updated(Err(failure)) => {
                    state.output.line(&format!("pengvin: {failure}"));
                    app.set_update_message(s(format!("{} What is installed is unchanged.", first_line(&failure))));
                }
                Done::Panicked => app.set_message(s("That stopped on an error of PengVIn's own. The terminal it was started from has the details.")),
            }
            state.closing || signalled
        };
        self.show_activity();
        self.show_output();
        self.fill_steps();
        if closing {
            let _ = slint::quit_event_loop();
        } else {
            self.refresh();
        }
    }

    fn write(&self, key: &str, value: Option<&toml::Value>) {
        let (file, profile) = {
            let state = self.state.borrow();
            let Some(snapshot) = state.snapshot.as_ref().filter(|_| state.activity == Activity::Idle) else {
                return;
            };
            (snapshot.file(), snapshot.profile.clone())
        };
        match settings::write(&file, profile.as_deref(), key, value) {
            Ok(()) => {
                self.app().set_message(s(""));
                self.refresh();
            }
            Err(failure) => self.app().set_message(s(failure.message())),
        }
    }

    fn set_text(&self, key: &str, raw: &str) {
        let raw = raw.trim();
        if raw.is_empty() {
            return self.write(key, None);
        }
        match settings::parsed(key, raw) {
            Ok(value) => self.write(key, Some(&value)),
            Err(why) => self.app().set_message(s(format!("{key}: {why}"))),
        }
    }

    fn choose(&self, key: &str, index: usize) {
        let value = {
            let state = self.state.borrow();
            let entry = state.snapshot.as_ref().and_then(|snapshot| snapshot.entry(key));
            entry.and_then(|entry| match &entry.shape {
                pengvin_core::config::Shape::Choice { options, .. } => options.get(index).map(|option| option.value.clone()),
                _ => None,
            })
        };
        if let Some(value) = value {
            self.write(key, Some(&value));
        }
    }

    fn pick(&self, key: &str, title: &str) {
        if self.state.borrow().activity != Activity::Idle {
            return;
        }
        if let Some(folder) = pengvin_gui::pick_folder(title) {
            self.set_text(key, &folder.to_string_lossy());
        }
    }

    fn select_profile(&self, index: usize) {
        {
            let mut state = self.state.borrow_mut();
            if state.activity != Activity::Idle {
                return;
            }
            let Some(snapshot) = &state.snapshot else { return };
            let chosen = index.checked_sub(1).map(|named| snapshot.profiles().get(named).cloned());
            state.profile = match chosen {
                None => None,
                Some(Some(name)) => Some(name),
                Some(None) => return,
            };
            state.opened = Opened::None;
        }
        self.refresh();
    }

    fn create_profile(&self, name: &str) {
        let file = {
            let state = self.state.borrow();
            let Some(snapshot) = state.snapshot.as_ref().filter(|_| state.activity == Activity::Idle) else {
                return;
            };
            snapshot.file()
        };
        let name = name.trim();
        match settings::add_profile(&file, name) {
            Ok(()) => {
                self.state.borrow_mut().profile = Some(name.to_owned());
                self.app().set_new_profile_name(s(""));
                self.app().set_message(s(""));
                self.refresh();
            }
            Err(failure) => self.app().set_message(s(failure.message())),
        }
    }

    fn install(&self) {
        if self.state.borrow().activity != Activity::Idle {
            return;
        }
        let app = self.app();
        match install::install() {
            Ok(installed) => app.set_update_message(s(format!(
                "Commit {} is installed, with its application shortcut.",
                installed.commit
            ))),
            Err(failure) => app.set_update_message(s(failure.message())),
        }
        self.refresh();
    }

    fn restart(&self) {
        let state = self.state.borrow();
        if state.activity != Activity::Idle {
            return;
        }
        let mut next = std::process::Command::new(install::current().join("pengvin"));
        next.arg("gui");
        if let Some(profile) = &state.profile {
            next.args(["--profile", profile]);
        }
        let error = next.exec();
        self.app().set_update_message(s(format!("Could not start the installed one: {error}")));
    }

    fn wire(self: &Rc<Self>) {
        let app = self.app();
        let me = self.clone();
        app.on_navigate(move |page| {
            me.app().set_page(page);
            match page {
                Page::Logs => me.fill_logs(),
                Page::Setup | Page::Updates => me.show_output(),
                _ => {}
            }
        });
        let me = self.clone();
        app.on_select_profile(move |index| me.select_profile(usize::try_from(index).unwrap_or(0)));
        let me = self.clone();
        app.on_create_profile(move |name| me.create_profile(&name));
        let me = self.clone();
        app.on_play(move || me.start(Activity::Playing));
        app.on_stop(child::stop);
        let me = self.clone();
        app.on_setup(move |component| {
            me.start(Activity::SettingUp(match component {
                Component::Mesa => Step::Mesa,
                Component::Fsr4 => Step::Fsr4,
            }));
        });
        let me = self.clone();
        app.on_update(move || me.start(Activity::Updating));
        let me = self.clone();
        app.on_install(move || me.install());
        let me = self.clone();
        app.on_remove_shortcut(move || {
            me.app().set_update_message(s(match install::remove_shortcut() {
                Ok(()) => "The application shortcut is removed.".to_owned(),
                Err(failure) => failure.message().to_owned(),
            }));
        });
        let me = self.clone();
        app.on_restart(move || me.restart());
        let me = self.clone();
        app.on_set_update_notice(move |enabled| {
            let saved = me.state.borrow_mut().notices.set_enabled(enabled);
            match saved {
                Ok(()) => me.check_updates(),
                Err(failure) => me.app().set_message(s(failure.message())),
            }
            me.fill_notices();
        });
        let me = self.clone();
        app.on_dismiss_update_notice(move || {
            me.state.borrow_mut().notices.check = Check::Idle;
            me.fill_notices();
        });
        let me = self.clone();
        app.on_refresh(move || me.refresh());
        app.on_open(|path| open(&path));
        let me = self.clone();
        app.on_choose_game(move || me.pick("game", "The game folder: game_scarlett_master.exe and shaders.rpf"));
        let me = self.clone();
        app.on_choose_path(move |key| me.pick(&key, &key));
        let me = self.clone();
        app.on_set_switch(move |key, on| me.write(&key, Some(&toml::Value::Boolean(on))));
        let me = self.clone();
        app.on_set_text(move |key, raw| me.set_text(&key, &raw));
        let me = self.clone();
        app.on_choose(move |key, index| me.choose(&key, usize::try_from(index).unwrap_or(usize::MAX)));
        let me = self.clone();
        app.on_clear(move |key| me.write(&key, None));
        let me = self.clone();
        app.on_select_group(move |group| {
            me.state.borrow_mut().group = group.to_string();
            me.fill_settings();
        });
        let me = self.clone();
        app.on_toggle_diagnostics(move |on| {
            me.state.borrow_mut().diagnostics = on;
            me.fill_settings();
        });
        let me = self.clone();
        app.on_open_log(move |item| {
            {
                let mut state = me.state.borrow_mut();
                state.opened = if item.live { Opened::Live } else { Opened::File(PathBuf::from(item.path.as_str())) };
                state.lines = match &state.opened {
                    Opened::File(path) => logs::tail(path),
                    Opened::None | Opened::Live => Vec::new(),
                };
            }
            me.show_log();
        });
        let me = self.clone();
        app.on_filter_log(move |index| {
            me.state.borrow_mut().level = usize::try_from(index).unwrap_or(0).min(logs::LEVELS.len() - 1);
            me.show_log();
        });
        let me = self.clone();
        app.on_search_log(move |_| me.show_log());
        let me = self.clone();
        self.ui.window().on_close_requested(move || {
            let mut state = me.state.borrow_mut();
            if state.activity == Activity::Idle {
                let _ = slint::quit_event_loop();
            } else {
                state.closing = true;
            }
            CloseRequestResponse::HideWindow
        });
    }
}

fn screenshots(app: &App, surface: &pengvin_gui::Offscreen, folder: &Path) -> std::io::Result<()> {
    let pages = [
        ("home", Page::Home),
        ("profiles", Page::Profiles),
        ("settings", Page::Settings),
        ("logs", Page::Logs),
        ("setup", Page::Setup),
        ("updates", Page::Updates),
    ];
    for (name, page) in pages {
        app.app().set_page(page);
        let path = folder.join(format!("{name}.png"));
        surface.save(&path)?;
        println!("{}", path.display());
    }
    Ok(())
}

fn opened(args: Args) -> Result<(), String> {
    let failed = |error: slint::PlatformError| error.to_string();
    let surface = args.screenshot.as_ref().map(|_| pengvin_gui::Offscreen::new(1280, 800)).transpose().map_err(failed)?;
    let _ = slint::set_xdg_app_id("pengvin");
    let ui = AppWindow::new().map_err(failed)?;
    let (notices, refused) = match Notices::load() {
        Ok(notices) => (notices, None),
        Err(failure) => (Notices { enabled: true, check: Check::Idle }, Some(failure)),
    };
    let app = Rc::new(App {
        ui,
        state: RefCell::new(State {
            profile: args.profile,
            snapshot: None,
            reading: 0,
            activity: Activity::Idle,
            output: Output::default(),
            progress: 0.0,
            failed: None,
            group: args.group.unwrap_or_default(),
            diagnostics: false,
            files: Vec::new(),
            opened: Opened::None,
            lines: Vec::new(),
            level: 0,
            notices,
            closing: false,
        }),
        feed: Arc::new(Feed::default()),
        settings: Rc::new(VecModel::default()),
    });
    APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
    app.wire();
    let ui = app.app();
    ui.set_settings(ModelRc::from(app.settings.clone()));
    ui.set_log_levels(strings(logs::LEVELS.map(|(label, _)| label)));
    ui.set_setup_title(s("Setup"));
    ui.set_setup_sub(s("What the title runs on: the patched Mesa driver of an AMD card, and AMD's FSR 4 files."));
    if let Some(failure) = refused {
        ui.set_message(s(failure.message()));
    }
    app.show_activity();
    if let (Some(surface), Some(folder)) = (&surface, &args.screenshot) {
        let profile = app.state.borrow().profile.clone();
        app.state.borrow_mut().snapshot = Some(Snapshot::read(profile));
        app.fill();
        app.ui.show().map_err(failed)?;
        return screenshots(&app, surface, folder).map_err(|error| format!("{}: {error}", folder.display()));
    }
    app.refresh();
    app.check_updates();
    app.ui.show().map_err(failed)?;
    let ran = slint::run_event_loop_until_quit().map_err(failed);
    APP.with(|slot| slot.borrow_mut().take());
    ran
}

pub fn run(args: Args) -> ExitCode {
    match opened(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("pengvin: the window cannot open: {why}");
            ExitCode::FAILURE
        }
    }
}
