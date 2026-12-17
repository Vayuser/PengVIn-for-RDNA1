pub mod ask;
mod bindings;
mod captures;
mod benchmark;
mod details;
mod logs;
mod notices;
pub(crate) mod preferences;
mod shaders;
mod updates;
mod view;

use std::cell::RefCell;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pengvin_core::config::Source;
use pengvin_gui::slint::{self, CloseRequestResponse, ComponentHandle, Model, ModelRc, VecModel};
use pengvin_gui::{
    Activity as Shown, App as Ui, AppWindow, BenchmarkRunItem, Component, FrameBand, Ink, LogItem, Page, RunFact, RunStat,
    SettingItem, StepState, Theme,
};

use crate::install::{self, Channel, Updated};
use crate::run::failure::Failure;
use crate::run::{self, Asked, Event, Phase, Reporter, Said, Stage, child};
use crate::settings;
use crate::setup::{self, Step};
use logs::Output;
use notices::{Check, Notices};
use preferences::Preferences;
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
    Benchmarking,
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
    Benchmarked(Result<ExitCode, String>),
    Panicked,
}

struct State {
    /// The config file the window reads and writes; None is the usual one.
    config: Option<PathBuf>,
    profile: Option<String>,
    snapshot: Option<Snapshot>,
    reading: u64,
    activity: Activity,
    watch: Option<child::Watch>,
    job_id: u64,
    monitors: Vec<String>,
    history_loading: bool,
    history_pending: bool,
    benchmark_report: Option<&'static str>,
    output: Output,
    progress: f32,
    shaders: shaders::Preparation,
    failed: Option<(Step, Failure)>,
    group: String,
    diagnostics: bool,
    /// The Settings search; while it holds a word, Settings lists the matching rows of every group.
    query: String,
    /// The layer (the file or a profile) whose rows the Settings model holds.
    listed: Option<Source>,
    files: Vec<logs::File>,
    opened: Opened,
    log_search: Arc<AtomicBool>,
    level: usize,
    /// The log, search and level the Logs page last showed: new text for the same three is that log growing.
    log_view: Option<(Opened, String, usize)>,
    notices: Notices,
    preferences: Preferences,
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
    update_timer: slint::Timer,
    settings: Rc<VecModel<SettingItem>>,
    bindings: RefCell<Option<bindings::Editor>>,
    capture: RefCell<Option<Arc<crate::light::Capture>>>,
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

/// The in-game screen's one-decimal frame rate, or the page's placeholder.
fn fps_value(value: Option<f64>) -> String {
    value.map_or_else(|| details::NOT_RECORDED.into(), |value| format!("{value:.1}"))
}

fn frame_value(value: Option<f64>) -> String {
    value.map_or_else(|| details::NOT_RECORDED.into(), |value| format!("{value:.1} ms"))
}

impl App {
    fn app(&self) -> Ui<'_> {
        self.ui.global::<Ui>()
    }

    fn refresh(&self) {
        let (id, config, profile) = {
            let mut state = self.state.borrow_mut();
            state.reading += 1;
            if state.snapshot.as_ref().is_some_and(|snapshot| snapshot.profile != state.profile) {
                state.failed = None;
                self.app().set_switching_profile(true);
            }
            (state.reading, state.config.clone(), state.profile.clone())
        };
        std::thread::spawn(move || {
            let snapshot = Snapshot::read_from(config.as_deref(), profile);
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
            app.set_switching_profile(false);
            app.set_default_profile(profile.is_none());
            app.set_config_shown(s(short(&snapshot.file())));
            app.set_config_path(s(snapshot.file().to_string_lossy()));
            app.set_config_exists(snapshot.file().is_file());
            let error = snapshot.loaded.as_ref().err().map_or("", Failure::message);
            let detail = error.strip_prefix(&format!("{}: ", snapshot.file().display())).unwrap_or(error);
            app.set_config_error(s(detail));
            app.set_repair_key(s(snapshot.repair.as_ref().map_or("", |(key, _)| key)));
            app.set_profiles(view::model(view::profiles(snapshot)));
            app.set_checks(view::model(view::checks(snapshot)));
            app.set_performance_history(snapshot.loaded.as_ref().is_ok_and(|l| l.resolved.settings.run.performance_history));
            app.set_ready(snapshot.loaded.as_ref().is_ok_and(|loaded| loaded.plan.is_ok()));
            app.set_headline(s(view::headline(snapshot)));
            let blocked = snapshot.loaded.as_ref().ok().and_then(|loaded| crate::benchmark::cli::blocker(&loaded.resolved.settings));
            app.set_benchmark_blocker(s(blocked.unwrap_or_default()));
            app.set_benchmark_hud(snapshot.loaded.as_ref().is_ok_and(|l| l.resolved.settings.display.hud));
            app.set_caption(s(view::caption(snapshot)));
            let last = snapshot.loaded.as_ref().ok().and_then(|loaded| loaded.last.as_ref());
            app.set_has_last(last.is_some());
            if let Some(last) = last {
                let last = view::last(last);
                app.set_last_title(s(last.title));
                app.set_last_detail(s(last.detail));
                app.set_last_bad(last.bad);
            }
            app.set_places(view::model(view::places(snapshot)));
            app.set_overrides(view::model(view::overrides(snapshot)));
            app.set_settings_place(s(view::settings_place(snapshot)));
            app.set_has_install(snapshot.installed.is_some());
            app.set_installed(s(snapshot.installed.as_ref().map_or("", |installed| installed.commit.as_str())));
            app.set_running(s(view::running()));
            app.set_restart_offered(snapshot.installed.is_some() && !snapshot.runs_installed);
        }
        self.fill_steps();
        self.fill_settings();
        self.fill_logs();
        self.fill_benchmarks();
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
                    step.meta = self.app().get_job();
                    step.progress = state.progress;
                } else if let Some((_, why)) = state.failed.as_ref().filter(|(failed, _)| *failed == status.step) {
                    view::setup_failure(&mut step, why);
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
        let diagnostics = state.diagnostics;
        let entries = snapshot.loaded.iter().flat_map(|loaded| &loaded.entries).filter(|entry| diagnostics || !entry.diagnostic);
        use slint::winit_030::WinitWindowAccessor;
        let monitors = self.ui.window().with_winit_window(|window| {
            window.available_monitors().filter_map(|monitor| monitor.name()).filter(|name| !name.is_empty()).collect::<Vec<_>>()
        }).unwrap_or_default();
        let items: Vec<SettingItem> = view::rows(entries, &groups, &group, &state.query).into_iter().map(|(entry, section)| {
            let mut item = view::setting(entry, &section, &own);
            if let Ok(loaded) = &snapshot.loaded {
                let display = &loaded.resolved.settings.display;
                item.unavailable = match entry.key.as_str() {
                    "input.mouse_tune" | "input.mouse_sensitivity" | "input.mouse_aim_sensitivity" => !loaded.resolved.settings.input.keyboard_mouse,
                    "display.frame_generation" => display.fidelityfx().preset().is_none()
                        && !display.frame_generation && !display.xefg && display.dlss_frame_generation == pengvin_gpu::vk::dlssg::Mode::Off,
                    "display.render_scale" => display.upscaler != pengvin_loader::resolution::Upscaler::Title,
                    "display.hdr_peak" | "display.hdr_paper_white" | "display.hdr_ui_white" => !display.hdr,
                    "display.perf_hud_scale" | "display.perf_hud_alpha" | "display.perf_hud_corner" => {
                        display.perf_hud == pengvin_core::hud::Level::Off
                    }
                    // Mini has no panel behind its line.
                    "display.perf_hud_background" => {
                        matches!(display.perf_hud, pengvin_core::hud::Level::Off | pengvin_core::hud::Level::Mini)
                    }
                    "display.hud_config" => !display.hud,
                    "display.upscaler_quality" => match display.upscaler {
                        pengvin_loader::resolution::Upscaler::Off => true,
                        pengvin_loader::resolution::Upscaler::Title => display.render_scale.is_some() || !loaded.resolved.settings.title.menu,
                        _ => false,
                    },
                    _ => false,
                };
            }
            if item.unavailable && entry.key == "display.upscaler_quality" {
                item.shown = s("Inactive");
            }
            if entry.key == "input.key_binds" {
                item.open = false;
                item.unavailable = !entry.help.is_empty();
                item.kind = pengvin_gui::SettingKind::Bindings;
                if item.chosen < 0 && !item.unavailable {
                    item.help = s("Custom bindings");
                }
            }
            if entry.key == "display.monitor" {
                item.kind = pengvin_gui::SettingKind::Choice;
                item.open = monitors.is_empty() || (!item.text.is_empty() && !monitors.iter().any(|m| m == item.text.as_str()));
                item.help = s("");
                item.choices = strings(std::iter::once("Automatic").chain(monitors.iter().map(String::as_str)));
                item.chosen = if item.text.is_empty() {
                    item.shown = s("Automatic");
                    0
                } else {
                    monitors.iter().position(|name| name == item.text.as_str()).map_or(-1, |i| i as i32 + 1)
                };
            }
            if item.open {
                item.choices = view::model(item.choices.iter().chain([s("Custom…")]).collect());
            }
            item
        }).filter(|item| !item.unavailable || item.here || item.key == app.get_focus_key()
            || matches!(item.key.as_str(), "display.frame_generation" | "input.key_binds" | "display.upscaler_quality")).collect();
        state.monitors = monitors;
        // The same rows of the same layer change in place, so a row being edited keeps its place and focus. Rows of
        // another layer are new rows: a value typed for one profile and not applied goes with that profile's rows
        // instead of staying in an editor that would write it to the next one.
        let same = state.listed.as_ref() == Some(&own)
            && items.len() == self.settings.row_count()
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
        app.set_settings_query(s(&state.query));
        app.set_settings_searching(view::searching(&state.query));
        state.group = group;
        state.listed = Some(own);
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
            let live = playing.then(view::live_item);
            let items: Vec<LogItem> = live.into_iter().chain(state.files.iter().map(view::log_item)).collect();
            app.set_logs(view::model(items));
            app.set_logs_folder(s(folder.filter(|dir| dir.is_dir()).map(|folder| folder.to_string_lossy().into_owned()).unwrap_or_default()));
        }
        self.show_log();
    }

    /// Logs, on the last run's own log while the folder still holds it.
    fn open_run_log(&self) {
        self.app().set_page(Page::Logs);
        self.fill_logs();
        {
            let mut state = self.state.borrow_mut();
            let log = state
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.loaded.as_ref().ok())
                .and_then(|loaded| loaded.last.as_ref())
                .map(|last| last.log.clone());
            let Some(log) = log else { return };
            let shown = match &state.opened {
                Opened::File(path) => Some(path.as_path()),
                Opened::None | Opened::Live => None,
            };
            let picked = logs::run_log(shown, &log, &state.files).filter(|picked| Some(*picked) != shown).map(Path::to_path_buf);
            if let Some(path) = picked {
                state.opened = Opened::File(path);
            }
        }
        self.show_log();
    }

    fn show_log(&self) {
        let app = self.app();
        let mut state = self.state.borrow_mut();
        state.log_search.store(true, Ordering::Relaxed);
        app.set_log_status(s(""));
        let query = app.get_log_query().to_string();
        let view = Some((state.opened.clone(), query.clone(), state.level));
        if state.log_view != view {
            // Another log, search or level: the pane drops a selection made in the old text.
            app.set_log_source(app.get_log_source().wrapping_add(1));
            state.log_view = view;
        }
        let level = logs::LEVELS[state.level].1;
        let (item, text) = match &state.opened {
            Opened::None => (LogItem::default(), String::new()),
            Opened::Live => (view::live_item(), logs::shown(state.output.lines(), &query, level)),
            Opened::File(path) => {
                let item = state.files.iter().find(|file| file.path == *path).map(view::log_item);
                if app.get_page() == Page::Logs {
                    let path = path.clone();
                    let flag = Arc::new(AtomicBool::new(false));
                    state.log_search = flag.clone();
                    let filtering = !query.is_empty() || level.is_some();
                    app.set_log_status(s(if filtering { "Searching log…" } else { "Reading log…" }));
                    let delay = if filtering { 180 } else { 0 };
                    slint::Timer::single_shot(std::time::Duration::from_millis(delay), move || {
                        if flag.load(Ordering::Relaxed) { return; }
                        std::thread::spawn(move || {
                            let result = logs::search(&path, &query, level, &flag);
                            post(move |app| {
                                if flag.load(Ordering::Relaxed) { return; }
                                let ui = app.app();
                                match result {
                                    Ok((lines, count)) => {
                                        let status = match count {
                                            0 if filtering => "No matches".to_owned(),
                                            n if filtering && n > lines.len() => format!("Last {} of {n} matches", lines.len()),
                                            1 if filtering => "1 match".to_owned(),
                                            n if filtering => format!("{n} matches"),
                                            _ => String::new(),
                                        };
                                        ui.set_log_text(s(lines.join("\n")));
                                        ui.set_log_status(s(status));
                                    }
                                    Err(error) => ui.set_log_status(s(format!("Couldn’t read log: {error}"))),
                                }
                            });
                        });
                    });
                }
                (item.unwrap_or_default(), String::new())
            }
        };
        app.set_log(item);
        app.set_log_level(state.level as i32);
        app.set_log_text(s(text));
    }

    fn show_output(&self) {
        let app = self.app();
        match app.get_page() {
            Page::Setup | Page::Updates | Page::Benchmark => {
                let state = self.state.borrow();
                app.set_output(s(logs::shown(state.output.lines(), "", None)));
            }
            Page::Logs if self.state.borrow().opened == Opened::Live => self.show_log(),
            _ => {}
        }
    }

    fn fill_benchmarks(&self) {
        if self.app().get_page() != Page::Benchmark { return; }
        let mut state = self.state.borrow_mut();
        if state.history_loading {
            state.history_pending = true;
            return;
        }
        state.history_loading = true;
        self.app().set_reading_history(true);
        std::thread::spawn(|| {
            let rows = benchmark::history(&benchmark::folder());
            post(move |app| {
                let pending = {
                    let mut state = app.state.borrow_mut();
                    state.history_loading = false;
                    std::mem::take(&mut state.history_pending)
                };
                app.show_history(rows);
                if pending { app.fill_benchmarks(); }
            });
        });
    }

    fn show_history(&self, rows: Vec<benchmark::Row>) {
        let app = self.app();
        let dir = benchmark::folder();
        let runs = rows.into_iter().map(|row| BenchmarkRunItem {
            id: s(row.id),
            when: s(row.when),
            output: s(row.output),
            preset: s(row.preset),
            fps: s(row.fps.map_or_else(String::new, |fps| format!("{fps:.1}"))),
            low: s(row.low.map_or_else(String::new, |low| format!("{low:.1}"))),
            delta: s(row.delta.map_or_else(String::new, |delta| format!("{delta:+.1}%"))),
            baseline: s(row.baseline),
            problem: s(row.problem),
        }).collect();
        app.set_reading_history(false);
        app.set_benchmark_folder(if dir.is_dir() { s(dir.to_string_lossy()) } else { s("") });
        app.set_benchmark_runs(view::model(runs));
    }

    /// Opens one export on the details page. A file that cannot be read is reported on the page.
    fn show_details(&self, run_id: &str) {
        let app = self.app();
        app.set_page(Page::Details);
        app.set_benchmark_detail_id(s(run_id));
        app.set_benchmark_detail_error(s(""));
        let path = benchmark::export_path(&benchmark::folder(), run_id);
        let meta = std::fs::metadata(&path).and_then(|data| data.modified()).map(benchmark::when).unwrap_or_default();
        app.set_benchmark_detail_meta(s(meta));
        let report = match details::read(&path) {
            Ok(report) => report,
            Err(error) => {
                app.set_benchmark_detail_verdict(s(""));
                app.set_benchmark_detail_valid(false);
                app.set_benchmark_detail_reasons(s(""));
                app.set_benchmark_detail_note(s(""));
                app.set_benchmark_detail_fps(view::model(Vec::new()));
                app.set_benchmark_detail_frames(view::model(Vec::new()));
                app.set_benchmark_detail_bands(view::model(Vec::new()));
                app.set_benchmark_detail_graph_note(s(""));
                app.set_benchmark_detail_graph_max(s(""));
                app.set_benchmark_detail_system(view::model(Vec::new()));
                app.set_benchmark_detail_settings(view::model(Vec::new()));
                app.set_benchmark_detail_error(s(error));
                return;
            }
        };
        let fps = |label: &str, value: Option<f64>, hero: bool| RunStat {
            label: s(label),
            value: s(fps_value(value)),
            hero,
        };
        let frame = |label: &str, value: Option<f64>| RunFact {
            label: s(label),
            value: s(frame_value(value)),
        };
        let measurements = report.measurements;
        app.set_benchmark_detail_fps(view::model(vec![
            fps(
                "Average FPS",
                measurements.mean_fps,
                measurements.mean_fps.is_some(),
            ),
            fps("1% low FPS", measurements.low_1_percent_fps, false),
            fps("Fastest 1% FPS", measurements.fastest_1_percent_fps, false),
            fps("0.1% low FPS", measurements.low_0_1_percent_fps, false),
            fps("Min FPS", measurements.min_fps, false),
        ].into_iter().filter(|stat| stat.value != details::NOT_RECORDED).collect()));
        app.set_benchmark_detail_frames(view::model(vec![
            frame("P5 frame time", measurements.p5_frame_ms),
            frame("P50 frame time", measurements.p50_frame_ms),
            frame("P95 frame time", measurements.p95_frame_ms),
            frame("P99 frame time", measurements.p99_frame_ms),
            frame("Max frame time", measurements.max_frame_ms),
        ].into_iter().filter(|fact| fact.value != details::NOT_RECORDED).collect()));
        app.set_benchmark_detail_bands(view::model(
            report
                .graph
                .bands
                .iter()
                .map(|band| FrameBand {
                    x: band.x as f32,
                    mean: band.mean as f32,
                    low: band.low as f32,
                    high: band.high as f32,
                    peak: band.peak as f32,
                })
                .collect(),
        ));
        app.set_benchmark_detail_graph_note(s(report.graph.duration_s.map_or_else(String::new, |seconds| format!("{seconds:.1} s"))));
        app.set_benchmark_detail_peak(s(frame_value(measurements.max_frame_ms)));
        app.set_benchmark_detail_graph_max(s(if report.graph.bands.is_empty() {
            String::new()
        } else {
            format!("{:.1} ms", report.graph.max_ms)
        }));
        app.set_benchmark_detail_verdict(s(&report.verdict));
        app.set_benchmark_detail_valid(report.qualifies);
        app.set_benchmark_detail_reasons(s(report.reasons.join("\n")));
        app.set_benchmark_detail_note(s(if report.diagnostic { "For diagnostics only." } else { "" }));
        let facts = |facts: Vec<details::Fact>| {
            view::model(
                facts
                    .into_iter()
                    .filter(|fact| fact.value != details::NOT_RECORDED)
                    .map(|fact| RunFact {
                        label: s(fact.label),
                        value: s(fact.value),
                    })
                    .collect(),
            )
        };
        app.set_benchmark_detail_system(facts(report.system));
        app.set_benchmark_detail_settings(facts(report.settings));
    }

    fn export_benchmark(&self, run_id: &str) {
        let source = benchmark::export_path(&benchmark::folder(), run_id);
        let Some(destination) = pengvin_gui::pick_save_file(
            "Export JSON",
            &format!("{run_id}.json"),
        ) else {
            return;
        };
        match benchmark::copy_export(&source, &destination) {
            Ok(()) => self.success(format!("Report saved to {}", short(&destination))),
            Err(error) => self.app().set_message(s(format!("Couldn't export report: {error}"))),
        }
    }

    fn back_to_benchmark(&self) {
        self.app().set_page(Page::Benchmark);
        self.fill_benchmarks();
    }

    fn fill_notices(&self) {
        let app = self.app();
        let state = self.state.borrow();
        app.set_notify_updates(state.notices.enabled);
        app.set_unstable_updates(state.notices.channel == Channel::Unstable);
        app.set_update_offer(s(if app.get_restart_offered() || state.activity == Activity::Updating { "" } else { state.notices.offer() }));
        app.set_checking(state.notices.check == Check::Checking);
        app.set_up_to_date(state.notices.check == Check::Current);
        app.set_check_error(s(match &state.notices.check {
            Check::Failed(why) => why,
            _ => "",
        }));
    }

    fn show_activity(&self) {
        let app = self.app();
        let activity = self.state.borrow().activity;
        self.state.borrow_mut().shaders.reset(&app, false);
        let (shown, job, name) = match activity {
            Activity::Idle => (Shown::Idle, "", app.get_output_name().to_string()),
            Activity::Playing => (Shown::Playing, "Starting…", "pengvin run".to_owned()),
            Activity::SettingUp(step) => (Shown::SettingUp, "Installing…", format!("pengvin setup {}", step.name())),
            Activity::Updating => (Shown::Updating, "Syncing with Radicle", "pengvin update".to_owned()),
            Activity::Benchmarking => (Shown::Benchmarking, "Starting benchmark…", "pengvin benchmark".to_owned()),
        };
        app.set_stopping(false);
        app.set_force_available(false);
        app.set_activity(shown);
        app.set_job(s(job));
        app.set_job_progress(0.0);
        app.set_output_name(s(name));
    }

    fn check_updates(&self, manual: bool) {
        let (channel, check_id) = {
            let mut state = self.state.borrow_mut();
            if (!manual && !state.notices.enabled)
                || state.activity == Activity::Updating
                || state.notices.check == Check::Checking
                || !install::runs_installed()
            {
                return;
            }
            state.notices.check = Check::Checking;
            self.app().set_update_message(s(""));
            self.app().set_update_error(s(""));
            state.notices.check_id += 1;
            (state.notices.channel, state.notices.check_id)
        };
        self.fill_notices();
        std::thread::spawn(move || {
            let found = install::available(channel, manual);
            post(move |app| {
                let mut state = app.state.borrow_mut();
                if state.notices.check != Check::Checking || state.notices.check_id != check_id {
                    return;
                }
                state.notices.check = match found {
                    Ok(Some(commit)) => Check::Available(commit),
                    Ok(None) => Check::Current,
                    Err(failure) => {
                        eprintln!("pengvin: {failure}");
                        let reason = failure.message().lines().next_back().unwrap_or("No release information received.");
                        Check::Failed(pengvin_core::logging::line(reason).text)
                    }
                };
                drop(state);
                app.fill_notices();
            });
        });
    }

    fn start(&self, activity: Activity) {
        let profile = {
            let mut state = self.state.borrow_mut();
            if !self.app().get_free() || state.activity != Activity::Idle || self.app().get_restart_offered() && activity == Activity::Updating {
                return;
            }
            state.activity = activity;
            if activity == Activity::Updating {
                state.notices.check = Check::Idle;
            }
            state.job_id += 1;
            // Watch from the UI thread before the Cancel affordance appears, so a click that lands
            // before the work starts is still one this activity honours. Nested watches (the
            // worker's, and the one a session takes) keep it pending.
            state.watch = Some(child::watch());
            state.benchmark_report = None;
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
        if activity == Activity::Updating {
            self.start_update();
        }
        app.set_output(s(""));
        // A new job's output: the panes drop a selection made in the last one's.
        app.set_output_source(app.get_output_source().wrapping_add(1));
        self.show_activity();
        self.fill_notices();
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
                let channel = self.state.borrow().notices.channel;
                work(move || {
                    let _watch = child::watch();
                    Done::Updated(install::update(&reporter, channel))
                });
            }
            Activity::Benchmarking => {
                app.set_page(Page::Benchmark);
                app.set_benchmark_status(s("Starting benchmark…"));
                work(move || Done::Benchmarked(benchmark::run(profile.as_deref(), &reporter)));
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
                    Said::Output(bytes) if state.activity == Activity::Updating => {
                        state.output.filtered(&bytes, |line| updates::keep_line(&app, line));
                    }
                    Said::Output(bytes) => state.output.bytes(&bytes),
                    Said::Installing(stage) => {
                        state.output.line(&stage);
                        app.set_job(s(&stage));
                        if matches!(state.activity, Activity::Playing | Activity::Benchmarking) {
                            app.set_shader_stage(s(stage));
                        }
                        stepped = true;
                    }
                    Said::Event(Event::Started { run, log, .. }) => {
                        state.output.line(&format!("run {run}, log {}", short(&log)));
                    }
                    Said::Event(Event::SessionStarted { session_id, log, .. }) => {
                        state.output.line(&format!("benchmark session {session_id}, log {}", short(&log)));
                        app.set_benchmark_status(s("Starting benchmark…"));
                    }
                    Said::Event(Event::BenchmarkStarted { run }) => {
                        state.output.line(&format!("benchmark {run} started"));
                        app.set_benchmark_status(s("Benchmark running"));
                    }
                    Said::Event(Event::BenchmarkEnded {
                        run, status, verdict, path, ..
                    }) => {
                        let outcome = match &verdict {
                            crate::benchmark::Verdict::Yes => "valid",
                            crate::benchmark::Verdict::No { .. } => "invalid",
                        };
                        let export = path
                            .as_ref()
                            .map_or_else(String::new, |path| format!(", export {}", short(path)));
                        state.output.line(&format!("benchmark {run}: {status}, verdict {outcome}{export}"));
                        state.benchmark_report = path.as_ref().map(|_| match verdict {
                            crate::benchmark::Verdict::Yes => "Valid run. Report saved.",
                            crate::benchmark::Verdict::No { reasons } if reasons == [crate::benchmark::Reason::Uncertified] => {
                                "Route check saved. Run again to measure performance."
                            }
                            crate::benchmark::Verdict::No { .. } => "Invalid run. Report saved.",
                        });
                        if let Some(message) = state.benchmark_report {
                            app.set_benchmark_status(s(message));
                        }
                    }
                    Said::Event(Event::Note { text }) => state.output.line(&text),
                    Said::Event(Event::Phase { phase, state: stage, code }) => {
                        if (phase, stage) == (Phase::Shaders, Stage::Finished) && !app.get_stopping() {
                            state.shaders.finish(&app, code.is_some_and(|c| c != 0));
                        }
                        state.shaders.reset(&app, (phase, stage) == (Phase::Shaders, Stage::Started));
                        let message = match (phase, stage) {
                            (Phase::Shaders, Stage::Started) => "Checking shader cache…",
                            (Phase::Shaders, Stage::Finished) => "Launching…",
                            (Phase::Title, Stage::Started) => "Playing",
                            (Phase::Warmup, Stage::Started) => "Warming up…",
                            (Phase::Measured, Stage::Started) => "Measuring…",
                            (Phase::Cooldown, Stage::Started) => "Cooling down…",
                            (_, Stage::Finished) => "Finishing…",
                        };
                        app.set_job(s(message));
                        if state.activity == Activity::Benchmarking {
                            app.set_benchmark_status(s(message));
                        }
                        app.set_job_progress(0.0);
                    }
                    Said::Event(Event::Shaders(progress)) => {
                        state.shaders.show(&app, progress);
                    }
                    Said::Event(Event::Building { done, total, .. }) => {
                        state.progress = done as f32 / total.max(1) as f32;
                        app.set_job_progress(state.progress);
                        stepped = true;
                    }
                    Said::Event(Event::Bench(benched)) => state.output.line(&benched.to_string()),
                    Said::Event(Event::Scene(scened)) => state.output.line(&scened.to_string()),
                    Said::Event(Event::Ended { code, outcome, record, .. }) => {
                        let outcome = pengvin_core::config::name(&outcome);
                        state.output.line(&format!("ended: {outcome} (exit {code}), record {}", short(&record)));
                    }
                    Said::Event(Event::Refused { kind, message, .. }) => {
                        state.output.line(&format!("pengvin: {message}"));
                        app.set_message(s(match kind {
                            "game" => "Title files missing",
                            "driver" => "Vulkan driver unavailable",
                            "requirement" => message.lines().next().unwrap_or(&message),
                            "build" => "Build failed",
                            "fetch" => "Download failed",
                            _ => &message,
                        }));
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
        let restart = matches!(&done, Done::Updated(Ok(Updated::To(_)))) && !stopped;
        let closing = {
            let mut state = self.state.borrow_mut();
            self.update_timer.stop();
            state.activity = Activity::Idle;
            state.watch = None;
            state.progress = 0.0;
            match done {
                Done::Played | Done::SetUp(_, Ok(())) => {}
                Done::SetUp(_, Err(_)) if stopped => state.output.line("cancelled"),
                Done::SetUp(step, Err(failure)) => {
                    state.output.line(&format!("pengvin: {failure}"));
                    state.failed = Some((step, failure));
                }
                Done::Updated(Ok(updated)) => {
                    state.notices.check = Check::Current;
                    app.set_has_install(true);
                    app.set_restart_offered(!install::runs_installed());
                    if let Updated::To(commit) = updated {
                        app.set_installed(s(commit));
                        app.set_update_message(s("Update installed"));
                    }
                }
                Done::Updated(Err(_)) if stopped => app.set_update_message(s("Update cancelled")),
                Done::Updated(Err(failure)) => {
                    updates::failure(&app, &state.output, &failure);
                    state.output.line(&format!("pengvin: {failure}"));
                }
                Done::Benchmarked(Ok(code)) => {
                    app.set_benchmark_status(s(if code == ExitCode::from(130) {
                        "Benchmark cancelled"
                    } else if let Some(message) = state.benchmark_report {
                        message
                    } else if code == ExitCode::SUCCESS {
                        "Benchmark finished"
                    } else {
                        "No report saved"
                    }));
                }
                Done::Benchmarked(Err(error)) => {
                    state.output.line(&format!("pengvin: {error}"));
                    app.set_benchmark_status(s(error));
                }
                Done::Panicked => app.set_message(s("An unexpected error occurred.")),
            }
            state.closing || signalled
        };
        self.show_activity();
        self.fill_notices();
        self.show_output();
        self.fill_steps();
        self.fill_benchmarks();
        if app.get_page() == Page::Captures && !closing { self.fill_captures(false); }
        if closing {
            let _ = slint::quit_event_loop();
        } else {
            if restart && app.get_restart_offered() {
                self.restart();
            }
            self.refresh();
        }
    }

    fn write(&self, key: &str, value: Option<&toml::Value>) {
        let (file, profile) = {
            let state = self.state.borrow();
            let Some(snapshot) = state.snapshot.as_ref().filter(|s| state.activity == Activity::Idle && s.profile == state.profile) else {
                return;
            };
            (snapshot.file(), snapshot.profile.clone())
        };
        let result = match key {
            "display.frame_generation" => {
                let selected = value.and_then(toml::Value::as_str);
                let amd = selected.map(|s| toml::Value::Boolean(s == "fsr"));
                let dlss = selected.map(|s| toml::Value::from(if matches!(s,"full"|"lite") {s} else {"off"}));
                let intel = selected.map(|s| toml::Value::Boolean(s == "xefg"));
                settings::write_all(&file, profile.as_deref(), &[(key, amd.as_ref()), ("display.dlss_frame_generation", dlss.as_ref()), ("display.xefg", intel.as_ref())])
            }
            "display.upscaler" => {
                let off = toml::Value::from("off");
                settings::write_all(&file, profile.as_deref(), &[(key, value), ("display.dlss", value.map(|_| &off))])
            }
            _ => settings::write(&file, profile.as_deref(), key, value),
        };
        match result {
            Ok(()) => {
                self.app().set_message(s(""));
                self.refresh();
            }
            Err(failure) => self.app().set_message(s(failure.message())),
        }
    }

    fn set_text(&self, key: &str, raw: &str) {
        let raw = raw.trim();
        if key == crate::pengvin_menu::shared::FRAME_INTERVAL {
            return match view::frame_interval(raw) {
                Ok(value) => self.write(key, Some(&value)),
                Err(why) => self.app().set_message(s(why)),
            };
        }
        if raw.is_empty() {
            return self.write(key, None);
        }
        if key == "input.key_binds" {
            let path = pengvin_core::paths::Place::new(raw);
            if let Err(why) = settings::binding_file(&path)
                .and_then(|text| rico::keyboard_events::bindings(&text).map(|_| ()))
            {
                return self.app().set_message(s(why));
            }
            return self.write(key, Some(&toml::Value::String(raw.to_owned())));
        }
        if matches!(key, "input.mouse_tune" | "display.hud_config") {
            let path = pengvin_core::paths::Place::new(raw);
            let file = path.metadata().ok().filter(|m| m.is_file() && m.len() <= 1_048_576)
                .and_then(|_| std::fs::read_to_string(&path).ok());
            let Some(text) = file else {
                return self.app().set_message(s("Choose a readable text file up to 1 MB."));
            };
            if key == "input.mouse_tune" && !rico::mouse_tune::valid(&text) {
                return self.app().set_message(s("Invalid mouse tuning file."));
            }
        }
        match settings::parsed(key, raw) {
            Ok(value) => self.write(key, Some(&value)),
            Err(why) => self.app().set_message(s(format!("{key}: {why}"))),
        }
    }

    fn choose(&self, key: &str, index: usize) {
        if key == "display.monitor" {
            let selected = index.checked_sub(1).and_then(|i| self.state.borrow().monitors.get(i).cloned());
            if index == 0 || selected.is_some() {
                self.write(key, selected.map(toml::Value::String).as_ref());
            }
            return;
        }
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
        let picked = match key {
            "display.hud_config" => pengvin_gui::pick_file("Choose MangoHud config"),
            "input.mouse_tune" => pengvin_gui::pick_file("Choose mouse tuning file"),
            "input.key_binds" => pengvin_gui::pick_file("Import key bindings"),
            _ => pengvin_gui::pick_folder(title),
        };
        if let Some(path) = picked {
            self.set_text(key, &path.to_string_lossy());
        }
    }

    /// Settings, on the group that holds `key`, with its row picked out. A diagnostic key turns the diagnostic
    /// groups on so its row is there.
    fn edit_setting(&self, key: &str) {
        {
            let mut state = self.state.borrow_mut();
            let Some(entries) = state.snapshot.as_ref().and_then(|snapshot| snapshot.loaded.as_ref().ok()).map(|loaded| &loaded.entries) else {
                return;
            };
            let Some((group, diagnostic)) = view::group_of(entries, key) else { return };
            let group = group.to_owned();
            state.group = group;
            state.diagnostics |= diagnostic;
            state.query.clear();
        }
        let app = self.app();
        app.set_focus_key(s(key));
        app.set_page(Page::Settings);
        self.fill_settings();
    }

    fn remember_profile(&self) {
        let mut state = self.state.borrow_mut();
        let profile = state.profile.clone();
        if let Err(error) = state.preferences.set_profile(profile) {
            self.app().set_message(s(error.message()));
        }
    }

    fn repaired(&self) {
        let result = {
            let state = self.state.borrow();
            let Some(snapshot) = state.snapshot.as_ref().filter(|_| state.activity == Activity::Idle) else { return };
            let Some((_, text)) = &snapshot.repair else { return };
            settings::repair(&snapshot.file(), text)
        };
        match result {
            Ok(path) => self.success(format!("Setting reset. Backup: {}", short(&path))),
            Err(error) => self.app().set_message(s(error.message())),
        }
        self.refresh();
    }

    fn success(&self, message: String) {
        let app = self.app();
        app.set_message(s(""));
        app.set_success(s(&message));
        let weak = self.ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_secs(5), move || {
            if let Some(window) = weak.upgrade() {
                let app = window.global::<Ui>();
                if app.get_success().as_str() == message {
                    app.set_success(s(""));
                }
            }
        });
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
        self.remember_profile();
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
                self.remember_profile();
                self.app().set_new_profile_name(s(""));
                self.app().set_message(s(""));
                self.refresh();
            }
            Err(failure) => self.app().set_message(s(failure.message())),
        }
    }

    fn restart(&self) {
        let state = self.state.borrow();
        if state.activity != Activity::Idle {
            return;
        }
        let mut next = std::process::Command::new(install::current().join("pengvin"));
        next.arg("gui");
        if let Some(profile) = &state.profile {
            next.arg(format!("--profile={profile}"));
        }
        let error = next.exec();
        self.app().set_update_message(s("Couldn’t restart PengVIn"));
        self.app().set_update_error(s(error.to_string()));
    }

    /// The theme changes on screen only once it is saved.
    fn set_theme(&self, theme: Theme) {
        let saved = self.state.borrow_mut().preferences.set_theme(theme);
        self.preference_saved(saved);
    }

    fn preference_saved(&self, saved: Result<(), Failure>) {
        match saved {
            Ok(()) => self.take_preferences(),
            Err(failure) => self.app().set_message(s(failure.message())),
        }
    }

    /// Shows what was just saved, which also holds any change another launcher window made.
    fn take_preferences(&self) {
        let (theme, enabled, channel) = {
            let state = self.state.borrow();
            (state.preferences.theme(), state.preferences.notify_updates(), state.preferences.update_channel())
        };
        self.ui.global::<Ink>().set_theme(theme);
        let mut state = self.state.borrow_mut();
        let switched = state.notices.channel != channel;
        let changed = switched || state.notices.enabled != enabled;
        if changed {
            state.notices.enabled = enabled;
            state.notices.channel = channel;
            state.notices.check = Check::Idle;
        }
        drop(state);
        if switched {
            self.app().set_update_message(s(""));
            self.app().set_update_error(s(""));
        }
        if changed {
            self.check_updates(switched);
        }
        self.fill_notices();
    }

    fn wire(self: &Rc<Self>) {
        self.wire_bindings();
        let app = self.app();
        let me = self.clone();
        app.on_navigate(move |page| {
            if me.app().get_page() == Page::Bindings && me.app().get_bindings_dirty() {
                return me.app().set_message(s("Save or discard your key changes first."));
            }
            me.bindings.borrow_mut().take();
            me.state.borrow().log_search.store(true, Ordering::Relaxed);
            me.app().set_focus_key(s(""));
            me.app().set_page(page);
            match page {
                Page::Logs => me.fill_logs(),
                Page::Captures => me.fill_captures(false),
                Page::Setup | Page::Updates => me.show_output(),
                Page::Benchmark => {
                    me.fill_benchmarks();
                    me.show_output();
                }
                _ => {}
            }
        });
        let me = self.clone();
        app.on_select_profile(move |index| me.select_profile(usize::try_from(index).unwrap_or(0)));
        let me = self.clone();
        app.on_create_profile(move |name| me.create_profile(&name));
        let me = self.clone();
        app.on_play(move || me.start(Activity::Playing));
        let me = self.clone();
        app.on_benchmark(move || me.start(Activity::Benchmarking));
        let me = self.clone();
        app.on_export_benchmark(move |id| me.export_benchmark(&id));
        let me = self.clone();
        app.on_open_benchmark(move |id| me.show_details(&id));
        let me = self.clone();
        app.on_back_to_benchmark(move || me.back_to_benchmark());
        let me = self.clone();
        app.on_stop(move || {
            let state = me.state.borrow();
            let ui = me.app();
            if state.activity == Activity::Idle || ui.get_stopping() || child::stopped() { return; }
            let job = state.job_id;
            ui.set_stopping(true);
            child::stop();
            let weak = Rc::downgrade(&me);
            slint::Timer::single_shot(std::time::Duration::from_secs(8), move || {
                if let Some(app) = weak.upgrade() && app.state.borrow().job_id == job && app.app().get_stopping() {
                    app.app().set_force_available(true);
                }
            });
        });
        let me = self.clone();
        app.on_force_stop(move || {
            if me.app().get_force_available() && me.app().get_stopping() && me.state.borrow().activity != Activity::Idle {
                me.app().set_force_available(false);
                child::stop();
            }
        });
        let me = self.clone();
        app.on_setup(move |component| {
            me.start(Activity::SettingUp(match component {
                Component::Mesa => Step::Mesa,
                Component::Fsr4 => Step::Fsr4,
                Component::Dlss => Step::Dlss,
                Component::Dlssg => Step::Dlssg,
                Component::Xess => Step::Xess,
                Component::Xefg => Step::Xefg,
            }));
        });
        let me = self.clone();
        app.on_update(move || me.start(Activity::Updating));
        let me = self.clone();
        app.on_check_updates(move || me.check_updates(true));
        let me = self.clone();
        app.on_remove_shortcut(move || {
            match install::remove_shortcut() {
                Ok(()) => me.success("Shortcut removed.".to_owned()),
                Err(failure) => me.app().set_message(s(failure.message())),
            }
        });
        let me = self.clone();
        app.on_restart(move || me.restart());
        let me = self.clone();
        app.on_set_update_notice(move |enabled| {
            let saved = me.state.borrow_mut().preferences.set_notify_updates(enabled);
            me.preference_saved(saved);
        });
        let me = self.clone();
        app.on_set_unstable_updates(move |unstable| {
            let channel = if unstable { Channel::Unstable } else { Channel::Stable };
            if !me.app().get_free() || me.state.borrow().notices.channel == channel {
                return;
            }
            let saved = me.state.borrow_mut().preferences.set_update_channel(channel);
            me.preference_saved(saved);
        });
        let me = self.clone();
        app.on_dismiss_update_notice(move || {
            me.state.borrow_mut().notices.check = Check::Idle;
            me.fill_notices();
        });
        let me = self.clone();
        app.on_set_theme(move |theme| me.set_theme(theme));
        let me = self.clone();
        app.on_repair_config(move || me.repaired());
        let me = self.clone();
        app.on_refresh(move || me.refresh());
        app.on_open(|path| open(&path));
        let me = self.clone();
        app.on_choose_game(move || me.pick("game", "Choose title folder"));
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
        app.on_edit_setting(move |key| me.edit_setting(&key));
        let me = self.clone();
        app.on_select_group(move |group| {
            me.app().set_focus_key(s(""));
            {
                let mut state = me.state.borrow_mut();
                state.group = group.to_string();
                state.query.clear();
            }
            me.fill_settings();
        });
        let me = self.clone();
        app.on_search_settings(move |query| {
            me.app().set_focus_key(s(""));
            me.state.borrow_mut().query = query.to_string();
            me.fill_settings();
        });
        let me = self.clone();
        app.on_toggle_diagnostics(move |on| {
            me.state.borrow_mut().diagnostics = on;
            me.fill_settings();
        });
        let me = self.clone();
        app.on_open_capture(move |path| {
            let file = if path.is_empty() { pengvin_gui::pick_file("Open performance capture") } else { Some(PathBuf::from(path.as_str())) };
            if let Some(file) = file {
                me.read_capture(file, false);
            }
        });
        let me = self.clone();
        app.on_export_capture(move || me.export_capture());
        let me = self.clone();
        app.on_open_log(move |item| {
            {
                let mut state = me.state.borrow_mut();
                state.opened = if item.live { Opened::Live } else { Opened::File(PathBuf::from(item.path.as_str())) };
            }
            me.show_log();
        });
        let me = self.clone();
        app.on_open_run_log(move || me.open_run_log());
        let me = self.clone();
        app.on_filter_log(move |index| {
            me.state.borrow_mut().level = usize::try_from(index).unwrap_or(0).min(logs::LEVELS.len() - 1);
            me.show_log();
        });
        let me = self.clone();
        app.on_search_log(move |_| me.show_log());
        let me = self.clone();
        self.ui.window().on_close_requested(move || {
            if me.app().get_page() == Page::Bindings && me.app().get_bindings_dirty() {
                me.app().set_message(s("Save or discard your key changes first."));
                return CloseRequestResponse::KeepWindowShown;
            }
            if me.state.borrow().activity == Activity::Idle {
                let _ = slint::quit_event_loop();
            } else {
                me.state.borrow_mut().closing = true;
                if me.app().get_preparing() {
                    me.app().invoke_stop();
                }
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
        ("captures", Page::Captures),
        ("setup", Page::Setup),
        ("updates", Page::Updates),
        ("benchmark", Page::Benchmark),
    ];
    for (name, page) in pages {
        app.app().set_page(page);
        if page == Page::Captures { app.fill_captures(true); }
        if page == Page::Benchmark {
            app.show_history(benchmark::history(&benchmark::folder()));
        }
        let path = folder.join(format!("{name}.png"));
        surface.save(&path)?;
        println!("{}", path.display());
    }
    if let Some(export) = benchmark::exports(&benchmark::folder()).first() {
        app.show_details(&export.run_id);
        let path = folder.join("details.png");
        surface.save(&path)?;
        println!("{}", path.display());
    }
    Ok(())
}

/// The launcher's state around its window, wired to it and with the parts that never change filled in.
fn assemble(ui: AppWindow, preferences: Preferences, profile: Option<String>, group: Option<String>) -> Rc<App> {
    ui.global::<Ink>().set_theme(preferences.theme());
    let notices = Notices {
        enabled: preferences.notify_updates(),
        channel: preferences.update_channel(),
        check_id: 0,
        check: Check::Idle,
    };
    let app = Rc::new(App {
        bindings: RefCell::default(),
        capture: RefCell::default(),
        ui,
        state: RefCell::new(State {
            config: None,
            profile,
            snapshot: None,
            reading: 0,
            activity: Activity::Idle,
            watch: None,
            job_id: 0,
            monitors: Vec::new(),
            history_loading: false,
            history_pending: false,
            benchmark_report: None,
            output: Output::default(),
            progress: 0.0,
            shaders: shaders::Preparation::default(),
            failed: None,
            group: group.unwrap_or_default(),
            diagnostics: false,
            query: String::new(),
            listed: None,
            files: Vec::new(),
            opened: Opened::None,
            log_search: Arc::default(),
            level: 0,
            log_view: None,
            notices,
            preferences,
            closing: false,
        }),
        feed: Arc::new(Feed::default()),
        update_timer: slint::Timer::default(),
        settings: Rc::new(VecModel::default()),
    });
    APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
    app.wire();
    let shown = app.app();
    shown.set_settings(ModelRc::from(app.settings.clone()));
    shown.set_log_levels(strings(logs::LEVELS.map(|(label, _)| label)));
    app
}

fn opened(args: Args) -> Result<(), String> {
    let failed = |error: slint::PlatformError| error.to_string();
    let surface = args.screenshot.as_ref().map(|_| pengvin_gui::Offscreen::new(1280, 800)).transpose().map_err(failed)?;
    let ui = AppWindow::new().map_err(failed)?;
    // set_xdg_app_id needs a Slint context; the backend reads it when it creates the OS window on show().
    slint::set_xdg_app_id("pengvin").map_err(failed)?;
    let (preferences, refused) = match Preferences::load() {
        Ok(preferences) => (preferences, None),
        Err(failure) => (Preferences::fresh(preferences::file()), Some(failure)),
    };
    let profile = args.profile.or_else(|| preferences.profile().filter(|name| {
        settings::resolve(None, None, &[]).is_ok_and(|base| base.profiles.contains(name))
    }));
    let app = assemble(ui, preferences, profile, args.group);
    let ui = app.app();
    if let Some(failure) = refused {
        ui.set_message(s(failure.message()));
    }
    app.show_activity();
    if let (Some(surface), Some(folder)) = (&surface, &args.screenshot) {
        let profile = app.state.borrow().profile.clone();
        app.state.borrow_mut().snapshot = Some(Snapshot::read(profile));
        app.fill();
        // Captures show settled frames: no opening, no transition caught halfway.
        app.ui.global::<Ink>().set_motion(false);
        app.ui.invoke_skip_intro();
        app.ui.show().map_err(failed)?;
        return screenshots(&app, surface, folder).map_err(|error| format!("{}: {error}", folder.display()));
    }
    app.refresh();
    app.check_updates(false);
    // The opening starts once the first frame is on screen, so a slow first frame does not eat into it.
    let window = app.ui.as_weak();
    let mut waiting = true;
    let notified = app.ui.window().set_rendering_notifier(move |state, _| {
        if waiting && matches!(state, slint::RenderingState::AfterRendering) {
            waiting = false;
            let window = window.clone();
            slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                if let Some(ui) = window.upgrade() {
                    ui.invoke_play_intro();
                }
            });
        }
    });
    app.ui.show().map_err(failed)?;
    // A renderer without frame notifications plays it straight away.
    if notified.is_err() {
        app.ui.invoke_play_intro();
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::{LogicalPosition, SharedString};

    /// The window after its timers ran and the layout settled: changes that wait for a laid-out frame are shown.
    fn settled(surface: &pengvin_gui::Offscreen) -> Vec<slint::Rgb8Pixel> {
        surface.frame();
        surface.frame()
    }

    #[test]
    fn an_override_pencil_brings_its_row_into_view() {
        let surface = pengvin_gui::Offscreen::new(1100, 700).expect("offscreen window");
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.toml");
        std::fs::write(&file, "").unwrap();
        let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(folder.path().join("gui.json")), None, None);
        app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(&file), None));
        app.ui.global::<Ink>().set_motion(false);
        app.ui.invoke_skip_intro();
        app.ui.show().unwrap();

        // The longest group, and its last row in the order Settings lists them.
        let (group, last, rows) = {
            let state = app.state.borrow();
            let snapshot = state.snapshot.as_ref().unwrap();
            let entries = &snapshot.loaded.as_ref().unwrap().entries;
            let group = snapshot
                .groups(false)
                .into_iter()
                .max_by_key(|group| entries.iter().filter(|entry| entry.group == *group).count())
                .unwrap()
                .to_owned();
            let mut rows: Vec<_> = entries.iter().filter(|entry| entry.group == group).collect();
            rows.sort_by_key(|entry| view::section(entry).0);
            (group, rows.last().unwrap().key.clone(), rows.len())
        };
        assert!(rows >= 12, "{group} has {rows} rows, too few to run past a 700 px window");

        // The group opened from its tab: the top of it, nothing picked.
        app.state.borrow_mut().group = group;
        app.app().set_page(Page::Settings);
        app.fill_settings();
        let top = settled(&surface);

        // The pencil for its last row, through the same handoff the Profiles page uses.
        app.edit_setting(&last);
        assert_eq!(app.app().get_focus_key(), last.as_str());
        let picked = settled(&surface);
        assert!(top != picked, "the picked row {last} stays out of view");
    }

    /// Keys typed into the window, as a keyboard sends them to the focused field.
    fn typed(app: &App, text: &str) {
        for key in text.chars() {
            pressed(app, SharedString::from(key.to_string()));
        }
    }

    fn pressed(app: &App, key: SharedString) {
        app.ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        app.ui.window().dispatch_event(WindowEvent::KeyReleased { text: key });
    }

    fn click(app: &App, (x, y): (f32, f32)) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        app.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        app.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        app.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    // Places in the Settings rail, which sits at the same spot from the window's top left at any window size.
    const SEARCH_FIELD: (f32, f32) = (180.0, 194.0);
    const APPEARANCE: (f32, f32) = (130.0, 241.0);
    const WIDTH: u32 = 900;
    const HEIGHT: u32 = 560;

    /// The launcher on its Settings page over a config file of its own, loaded on `profile` the way a refresh
    /// loads it.
    fn settings_window(config: &str, profile: Option<&str>, group: &str) -> (pengvin_gui::Offscreen, tempfile::TempDir, PathBuf, Rc<App>) {
        let surface = pengvin_gui::Offscreen::new(WIDTH, HEIGHT).expect("offscreen window");
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.toml");
        std::fs::write(&file, config).unwrap();
        let preferences = Preferences::fresh(folder.path().join("gui.json"));
        let app = assemble(AppWindow::new().unwrap(), preferences, profile.map(str::to_owned), Some(group.to_owned()));
        app.state.borrow_mut().config = Some(file.clone());
        refreshed(&app, &file);
        app.ui.global::<Ink>().set_motion(false);
        app.ui.invoke_skip_intro();
        app.ui.show().unwrap();
        app.app().set_page(Page::Settings);
        (surface, folder, file, app)
    }

    /// The refresh a write or a profile switch started, as far as Settings goes: the file read again on the
    /// window's profile and the page filled from it. (The rest of `fill` reads the player's log folders.)
    fn refreshed(app: &App, file: &Path) {
        let profile = app.state.borrow().profile.clone();
        app.state.borrow_mut().snapshot = Some(Snapshot::read_from(Some(file), profile));
        app.fill_settings();
    }

    /// One setting's value in a layer of the config file: the file's own, or a profile's.
    fn written(file: &Path, profile: Option<&str>, key: &str) -> Option<toml::Value> {
        let text = std::fs::read_to_string(file).unwrap();
        let mut table: toml::Table = toml::from_str(&text).unwrap();
        if let Some(profile) = profile {
            table = table.get("profile")?.get(profile)?.as_table()?.clone();
        }
        let (section, name) = key.split_once('.').unwrap();
        table.get(section)?.get(name).cloned()
    }

    #[test]
    fn changing_upscaler_preserves_the_generator_and_switching_generator_clears_the_other() {
        let (_surface, _folder, file, app) = settings_window("[profile.a.display]\nupscaler = 'fsr4'\ndlss = 'm'\n", Some("a"), "Graphics");
        let pick = |key: &str, value: &str| {
            let index = {
                let state = app.state.borrow();
                let entry = state.snapshot.as_ref().unwrap().entry(key).unwrap();
                let pengvin_core::config::Shape::Choice { options, .. } = &entry.shape else { panic!("{key}") };
                options.iter().position(|o| o.value.as_str() == Some(value)).unwrap()
            };
            app.choose(key, index);
            refreshed(&app, &file);
        };
        let read = |key| written(&file, Some("a"), key).unwrap();
        pick("display.frame_generation", "lite");
        pick("display.upscaler", "xess");
        assert_eq!(read("display.upscaler").as_str(), Some("xess"));
        assert_eq!(read("display.dlss").as_str(), Some("off"));
        assert_eq!(read("display.dlss_frame_generation").as_str(), Some("lite"));
        assert_eq!(read("display.frame_generation").as_bool(), Some(false));
        let multiplier = "display.dlss_frame_generation_frames";
        app.choose(multiplier, 4);
        refreshed(&app, &file);
        assert_eq!(read(multiplier).as_integer(), Some(6));
        pick("display.frame_generation", "fsr");
        {
            let state = app.state.borrow();
            let entry = state.snapshot.as_ref().unwrap().entry(multiplier).unwrap();
            let pengvin_core::config::Shape::Choice { options, .. } = &entry.shape else { panic!("multiplier") };
            assert_eq!(options.len(), 1);
            assert_eq!(options[0].value.as_integer(), Some(2));
        }
        assert_eq!(read("display.dlss_frame_generation").as_str(), Some("off"));
        assert_eq!(read("display.frame_generation").as_bool(), Some(true));
        pick("display.upscaler", "off");
        assert_eq!(read("display.frame_generation").as_bool(), Some(false));
    }

    #[test]
    fn a_value_typed_for_one_profile_is_written_to_it_and_not_to_the_next() {
        let (surface, _folder, file, app) = settings_window("[profile.a]\n[profile.b]\n", Some("a"), "Display");
        // The one row a search for its key leaves.
        click(&app, SEARCH_FIELD);
        typed(&app, "display.output");
        assert_eq!(app.settings.iter().map(|item| item.key.to_string()).collect::<Vec<_>>(), ["display.output"]);

        // Control boxes down the control column, just inside their left edge, left of their text.
        let column = WIDTH - 72 - 280 + 4;
        let control = |pixel: &slint::Rgb8Pixel| (pixel.r, pixel.g, pixel.b) == (0x22, 0x1f, 0x23);
        let boxes = |frame: &[slint::Rgb8Pixel]| -> Vec<u32> {
            (150..HEIGHT).filter(|y| control(&frame[(y * WIDTH + column) as usize])).collect()
        };
        // The choice box's last entry, Custom…, opens the value editor: the box clicked open, then picked with the
        // keys, as the list scrolls past the window.
        let choice = boxes(&settled(&surface))[0];
        click(&app, (column as f32 + 100.0, (choice + 16) as f32));
        settled(&surface);
        for _ in 0..app.settings.row_data(0).unwrap().choices.row_count() {
            pressed(&app, slint::platform::Key::DownArrow.into());
        }
        pressed(&app, slint::platform::Key::Return.into());
        // The editor is the second control box down the control column, under the choice box.
        let boxes = boxes(&settled(&surface));
        let starts: Vec<u32> = boxes.iter().copied().filter(|y| !boxes.contains(&(y - 1))).collect();
        assert_eq!(starts.len(), 2, "the choice box and the editor under it: {starts:?}");
        let editor = (column as f32 + 40.0, (starts[1] + 20) as f32);

        // Typed and applied in profile a: it is written there, the search kept.
        click(&app, editor);
        typed(&app, "3000x1200");
        pressed(&app, slint::platform::Key::Return.into());
        assert_eq!(written(&file, Some("a"), "display.output"), Some("3000x1200".into()));
        refreshed(&app, &file);
        assert_eq!(app.app().get_settings_query(), "display.output");
        assert!(app.settings.row_data(0).unwrap().here);

        // A second value typed and not applied, then profile b opened: the draft is not carried over to b.
        for _ in 0.."3000x1200".len() {
            pressed(&app, slint::platform::Key::Backspace.into());
        }
        typed(&app, "2400x1000");
        app.select_profile(2);
        refreshed(&app, &file);
        assert_eq!(app.state.borrow().snapshot.as_ref().unwrap().own(), Source::Profile("b".into()));
        assert_eq!(app.settings.row_data(0).unwrap().key, "display.output");
        pressed(&app, slint::platform::Key::Return.into());
        assert_eq!(written(&file, Some("b"), "display.output"), None);
        assert_eq!(written(&file, Some("a"), "display.output"), Some("3000x1200".into()));
    }

    #[test]
    fn the_settings_search_field_filters_as_typed_and_empties_when_the_search_ends() {
        let (_surface, _folder, _file, app) = settings_window("", None, "Input");
        let listed = || app.settings.iter().map(|item| (item.key.to_string(), item.section.to_string())).collect::<Vec<_>>();
        let only_input = |rows: &[(String, String)]| {
            let state = app.state.borrow();
            let entries = &state.snapshot.as_ref().unwrap().loaded.as_ref().unwrap().entries;
            !rows.is_empty() && rows.iter().all(|(key, _)| view::group_of(entries, key).map(|(group, _)| group) == Some("Input"))
        };
        assert!(only_input(&listed()));
        assert!(!app.app().get_settings_searching());

        // The search field, the first thing in the rail, focused by a click and typed into.
        click(&app, SEARCH_FIELD);
        typed(&app, "hud");
        assert_eq!(app.app().get_settings_query(), "hud");
        assert!(app.app().get_settings_searching());
        let found = listed();
        assert!(found.iter().any(|(key, _)| key.starts_with("display.")), "{found:?}");
        assert!(found.iter().all(|(_, section)| section.starts_with("Display · ")), "{found:?}");
        // A setting written while searching refills the page with the search kept.
        app.fill_settings();
        assert_eq!(listed(), found);

        // A group's tab ends the search: the group is listed again and the field is empty, so the next key starts a
        // new search instead of adding to the old one.
        app.app().invoke_select_group(s("Input"));
        assert_eq!(app.app().get_settings_query(), "");
        assert!(only_input(&listed()));
        typed(&app, "x");
        assert_eq!(app.app().get_settings_query(), "x");

        // A Profiles pencil ends it the same way, on the pencil's own group.
        app.edit_setting("display.vsync");
        assert_eq!(app.app().get_settings_query(), "");
        let shown = listed();
        assert!(!shown.is_empty() && shown.iter().all(|(key, _)| key.starts_with("display.")), "{shown:?}");
        typed(&app, "y");
        assert_eq!(app.app().get_settings_query(), "y");

        // Appearance ends it too, so the box is not left holding words while the pane shows the theme.
        click(&app, APPEARANCE);
        assert_eq!(app.app().get_settings_query(), "");
        click(&app, SEARCH_FIELD);
        typed(&app, "z");
        assert_eq!(app.app().get_settings_query(), "z");

        // Spaces alone are no search: the open group stays listed and picked out in the rail.
        app.app().invoke_search_settings(s("  "));
        assert!(!app.app().get_settings_searching());
        assert_eq!(listed(), shown);

        // Diagnostics turned on during a search adds the matches of its groups, with the search kept.
        let diagnostic = {
            let state = app.state.borrow();
            let entries = &state.snapshot.as_ref().unwrap().loaded.as_ref().unwrap().entries;
            entries.iter().find(|entry| entry.diagnostic).expect("a diagnostic setting").key.clone()
        };
        app.app().invoke_search_settings(s(&diagnostic));
        assert!(!listed().iter().any(|(key, _)| *key == diagnostic));
        app.app().invoke_toggle_diagnostics(true);
        assert!(listed().iter().any(|(key, _)| *key == diagnostic));
        assert_eq!(app.app().get_settings_query(), diagnostic.as_str());
    }
}
