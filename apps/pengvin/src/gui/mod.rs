pub mod ask;
mod bindings;
mod captures;
mod benchmark;
mod details;
mod dev;
mod experiments;
mod logs;
mod mods;
pub(crate) use mods::keep_one_kerosene;
#[cfg(test)]
pub(crate) use mods::kerosene_test_library;
mod notices;
mod transfer;
pub(crate) mod preferences;
pub(crate) mod shaders;
mod space;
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
use pengvin_gui::slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use pengvin_gui::slint::{self, CloseRequestResponse, ComponentHandle, Model, ModelRc, VecModel};
use pengvin_gui::{
    Activity as Shown, App as Ui, AppWindow, BenchmarkRunItem, Component, FrameBand, Ink, LogItem, Page, RunFact,
    RunScene, RunStat, SettingItem, StepState, Theme,
};

use crate::graphics_ui;
use crate::install::{self, Channel, Updated};
use crate::pengvin_menu::shared;
use crate::run::failure::Failure;
use crate::run::{self, Asked, Event, Phase, Reporter, Said, Stage, child};
use crate::settings;
use crate::setup::{self, Step};
use logs::Output;
use notices::{Check, Notices};
use pengvin_loader::graphics_settings::Preset;
use preferences::Preferences;
use pengvin_gpu::vk::context::{Adapter, parse_gpu};
use view::{Snapshot, s, short, strings};

const FLUXER_URL: &str = "https://fluxer.gg/eP3RLDyP";

#[derive(clap::Args)]
pub struct Args {
    /// Open on this [profile.NAME] of the config file.
    #[arg(short, long, value_name = "NAME")]
    profile: Option<String>,
    /// Read and write another config file than ~/.config/PengVIn/config.toml, for play and setup too.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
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
    Reviewing,
    Previewing,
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
    Reviewed(Result<crate::dev_builds::Plan, String>),
    Previewed(Result<PathBuf, String>),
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
    /// The monitors plugged in, each with its refresh rate in Hz.
    monitors: Vec<(String, Option<u32>)>,
    /// Friendly EDID display names keyed by connector port (`DP-1` -> `AW3423DWF`).
    monitor_names: std::collections::HashMap<String, String>,
    /// Quick-settings edits buffered in memory until 5 seconds after the last click (or launch/exit).
    pending_quick: Vec<(&'static str, Option<toml::Value>)>,
    quick_write_token: u64,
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
    /// The cards Play can run on, best first, and the one picked.
    gpus: Vec<Adapter>,
    gpu: usize,
    closing: bool,
    dev: dev::Dev,
    /// The writes a preset pick makes, waiting for Apply.
    confirming: Option<(Option<String>, Vec<(&'static str, toml::Value)>)>,
    achievements_filter: i32,
    revealed_achievements: std::collections::HashSet<String>,
    /// The next Play leaves `title.mods` unset for that run only (Play without mods).
    without_mods: bool,
    space: space::Space,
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
    experiment_timer: slint::Timer,
    popup_timer: slint::Timer,
    experiment_shaders: std::cell::RefCell<shaders::Preparation>,
    experiments: RefCell<Option<Arc<experiments::Session>>>,
    studio_data: RefCell<experiments::Studio>,
    settings: Rc<VecModel<SettingItem>>,
    bindings: RefCell<Option<bindings::Editor>>,
    capture: RefCell<Option<Arc<crate::light::Capture>>>,
    mods: RefCell<mods::Shelf>,
    transfer: RefCell<Option<transfer::Dialog>>,
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// A card as the picker names it: the model without its maker or driver. An integrated card's Vulkan name is often
/// the processor's, so it takes the PCI database's name for it instead ("Radeon 610M"), else "Integrated graphics".
fn gpu_label(card: &Adapter, pci_ids: Option<&str>) -> String {
    if card.integrated {
        return pci_ids
            .and_then(|ids| pci_name(ids, card.vendor, card.device))
            .unwrap_or_else(|| "Integrated graphics".to_owned());
    }
    let name = card.name.split(" (").next().unwrap_or(&card.name);
    ["AMD Radeon ", "NVIDIA GeForce ", "NVIDIA ", "AMD ", "Intel(R) ", "Intel "]
        .iter()
        .find_map(|maker| name.strip_prefix(maker))
        .unwrap_or(name)
        .to_owned()
}

/// A device's name in pci.ids: its marketing name in brackets when there is one ("Granite Ridge [Radeon 610M]").
fn pci_name(ids: &str, vendor: u32, device: u32) -> Option<String> {
    let (vendor, device) = (format!("{vendor:04x} "), format!("\t{device:04x} "));
    let mut lines = ids.lines().skip_while(|line| !line.starts_with(&vendor)).skip(1);
    let line = lines.by_ref().take_while(|line| line.starts_with('\t') || line.starts_with('#')).find(|line| line.starts_with(&device))?;
    let name = line[device.len()..].trim();
    let name = name.split_once('[').and_then(|(_, rest)| rest.split_once(']')).map_or(name, |(inside, _)| inside);
    Some(name.to_owned()).filter(|name| !name.is_empty())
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
        self.read_monitors();
    }

    /// Asks the event loop for the monitors. The window's own list is wrong on Wayland: it holds every monitor
    /// plugged in at the start twice, and keeps one of the two after the monitor is unplugged.
    fn read_monitors(&self) {
        let _ = slint::winit_030::invoke_from_active_event_loop(|event_loop| {
            let monitors = event_loop
                .available_monitors()
                .filter_map(|monitor| {
                    let name = monitor.name().filter(|name| !name.is_empty())?;
                    let hz = monitor.refresh_rate_millihertz().map(|mhz| (mhz + 500) / 1000).filter(|&hz| hz > 0);
                    Some((name, hz))
                })
                .collect();
            if let Some(app) = APP.with(|app| app.borrow().clone()) {
                app.show_monitors(monitors, pengvin_linux::drm::connector_display_names);
            }
        });
    }

    fn show_monitors(
        &self,
        monitors: Vec<(String, Option<u32>)>,
        names: impl FnOnce() -> std::collections::HashMap<String, String>,
    ) {
        if self.state.borrow().monitors == monitors {
            return;
        }
        let names = names();
        {
            let mut state = self.state.borrow_mut();
            state.monitors = monitors;
            state.monitor_names = names;
        }
        self.fill_quick_monitors();
        self.fill_settings();
    }

    fn monitor_labels(monitors: &[(String, Option<u32>)], names: &std::collections::HashMap<String, String>) -> Vec<String> {
        let mut counts = std::collections::HashMap::<&str, usize>::new();
        let raw: Vec<&str> = monitors
            .iter()
            .map(|(port, _)| names.get(port).map_or(port.as_str(), String::as_str))
            .collect();
        for name in &raw {
            *counts.entry(name).or_insert(0) += 1;
        }
        monitors
            .iter()
            .zip(raw)
            .map(|((port, _), name)| {
                if counts.get(name).copied().unwrap_or(0) > 1 && name != port {
                    format!("{name} ({port})")
                } else {
                    name.to_owned()
                }
            })
            .collect()
    }

    fn fill_quick_monitors(&self) {
        let state = self.state.borrow();
        let pending = state
            .pending_quick
            .iter()
            .find(|(k, _)| *k == "display.monitor")
            .map(|(_, v)| v.as_ref().and_then(|val| val.as_str()));
        let selected = match pending {
            Some(chosen) => chosen,
            None => state
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.loaded.as_ref().ok())
                .and_then(|loaded| loaded.resolved.settings.display.monitor.as_ref())
                .map(|monitor| monitor.as_str()),
        };
        let labels = Self::monitor_labels(&state.monitors, &state.monitor_names);
        let mut names: Vec<String> = std::iter::once("Automatic".to_owned())
            .chain(labels)
            .collect();
        let index = match selected {
            None => 0,
            Some(chosen) => {
                if let Some(pos) = state.monitors.iter().position(|(name, _)| name == chosen) {
                    pos + 1
                } else {
                    let display = state.monitor_names.get(chosen).map_or(chosen, String::as_str);
                    names.push(display.to_owned());
                    names.len() - 1
                }
            }
        };
        let app = self.app();
        app.set_monitors(strings(names));
        app.set_monitor(i32::try_from(index).unwrap_or(0));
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
        self.fill_mods(None);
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
            let check_items = view::checks(snapshot);
            let is_ready = snapshot.loaded.as_ref().is_ok_and(|loaded| loaded.plan.is_ok());
            app.set_checks_mark(view::checks_mark(&check_items, is_ready));
            app.set_checks(view::model(check_items));
            app.set_performance_history(snapshot.loaded.as_ref().is_ok_and(|l| l.resolved.settings.run.performance_history));
            app.set_ready(is_ready);
            let pending_console = state
                .pending_quick
                .iter()
                .find(|(k, _)| *k == "title.console")
                .and_then(|(_, v)| v.as_ref()?.as_str());
            let is_series_s = match pending_console {
                Some(v) => v.eq_ignore_ascii_case("series-s"),
                None => snapshot.loaded.as_ref().is_ok_and(|l| {
                    l.resolved.settings.title.console == pengvin_gpu::console::Console::SeriesS
                }),
            };
            app.set_console_mode(if is_series_s { 0 } else { 1 });
            app.set_headline(s(view::headline(snapshot)));
            let (warning, fix) = view::card_warning(snapshot);
            let shown = state.preferences.card_dismissed() != Some(warning.as_str());
            app.set_card_warning(if shown { warning } else { s("") });
            app.set_card_fix(fix);
            app.set_caption(s(view::caption(snapshot)));
            let last = snapshot.loaded.as_ref().ok().and_then(|loaded| loaded.last.as_ref());
            app.set_has_last(last.is_some());
            if let Some(last) = last {
                let last = view::last(last);
                app.set_last_title(s(last.title));
                app.set_last_detail(s(last.detail));
                app.set_last_bad(last.bad);
            }
            app.set_play_time(s(crate::playtime::total(snapshot.played.seconds)));
            app.set_last_played(s(crate::playtime::day(snapshot.played.last, crate::run::clock::now(), crate::run::clock::date)));
            app.set_places(view::model(view::places(snapshot)));
            app.set_overrides(view::model(view::overrides(snapshot)));
            app.set_settings_place(s(view::settings_place(snapshot)));
            app.set_has_install(snapshot.installed.is_some());
            app.set_has_shortcut(install::has_shortcut());
            app.set_installed(s(snapshot.installed.as_ref().map_or("", |installed| installed.commit.as_str())));
            app.set_on_unstable(false);
            app.set_running(s(view::running()));
            app.set_restart_offered(snapshot.installed.is_some() && !snapshot.runs_installed);
        }
        self.fill_quick_monitors();
        self.fill_steps();
        self.fill_settings();
        self.fill_logs();
        self.fill_benchmarks();
        self.fill_notices();
        self.fill_achievements();
    }

    fn reload_achievements(&self) {
        let profile = self.state.borrow().profile.clone();
        let fresh = pengvin_core::achievements::list_for_profile(profile.as_deref());
        if let Some(snapshot) = self.state.borrow_mut().snapshot.as_mut() {
            snapshot.achievements = fresh;
        }
        self.fill_achievements();
    }

    fn fill_achievements(&self) {
        let state = self.state.borrow();
        let items = state
            .snapshot
            .as_ref()
            .map(|snap| snap.achievements.as_slice())
            .unwrap_or(&[]);
        let summary = pengvin_core::achievements::summary_of(items);
        let pct = summary.percent();
        let ratio = if summary.total == 0 {
            0.0
        } else {
            summary.unlocked as f32 / summary.total as f32
        };
        let app = self.app();
        app.set_achievements_populated(pengvin_core::achievements::is_catalog_populated());
        app.set_achievements_count(s(format!("{} / {}", summary.unlocked, summary.total)));
        app.set_achievements_detail(s(format!(
            "{} of {} unlocked · {} / {} G ({pct}%)",
            summary.unlocked, summary.total, summary.gamerscore_unlocked, summary.gamerscore_total
        )));
        app.set_achievements_ratio(ratio);
        app.set_achievements_filter(state.achievements_filter);

        let filter = state.achievements_filter;
        let mut platinum: Option<pengvin_gui::AchievementItem> = None;
        let mut unlocked_rows = Vec::new();
        let mut locked_rows = Vec::new();
        let mut hidden_rows = Vec::new();
        for a in items {
            let matches_filter = match filter {
                1 => a.unlocked,
                2 => !a.unlocked,
                _ => true,
            };
            if !matches_filter {
                continue;
            }
            let (has_icon, icon) = a
                .icon
                .as_deref()
                .and_then(|p| slint::Image::load_from_path(Path::new(p)).ok())
                .map_or_else(|| (false, slint::Image::default()), |img| (true, img));
            let revealed = state.revealed_achievements.contains(&a.id);
            let item = pengvin_gui::AchievementItem {
                id: s(&a.id),
                name: s(&a.name),
                description: s(if a.unlocked || !a.hidden || revealed {
                    &a.description
                } else {
                    &a.locked_description
                }),
                gamerscore: a.gamerscore as i32,
                unlocked: a.unlocked,
                unlocked_at: s(pengvin_core::achievements::format_timestamp(a.unlocked_at)),
                progress: a.progress as i32,
                hidden: a.hidden,
                revealed,
                has_icon,
                icon,
            };
            if a.gamerscore == 0 && platinum.is_none() {
                platinum = Some(item);
            } else if a.unlocked {
                unlocked_rows.push(item);
            } else if a.hidden {
                hidden_rows.push(item);
            } else {
                locked_rows.push(item);
            }
        }
        match platinum {
            Some(item) => {
                app.set_has_platinum(true);
                app.set_platinum_achievement(item);
            }
            None => {
                app.set_has_platinum(false);
                app.set_platinum_achievement(pengvin_gui::AchievementItem::default());
            }
        }
        app.set_unlocked_achievements(view::model(unlocked_rows));
        app.set_locked_achievements(view::model(locked_rows));
        app.set_hidden_achievements(view::model(hidden_rows));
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
        // Offered only where it changes a value; it still removes every key the group sets.
        app.set_group_reset(snapshot.loaded.as_ref().is_ok_and(|loaded| {
            snapshot.reset(&group).iter().any(|key| loaded.resettable.contains(key))
        }));
        let diagnostics = state.diagnostics;
        let entries = snapshot.loaded.iter().flat_map(|loaded| &loaded.entries).filter(|entry| diagnostics || !entry.diagnostic);
        let monitors = state.monitors.clone();
        let current_monitor = self.ui.window().with_winit_window(|window| {
            window.current_monitor().and_then(|monitor| monitor.name()).filter(|name| !name.is_empty())
        }).flatten();
        let selected_monitor = snapshot.loaded.as_ref().ok()
            .and_then(|loaded| loaded.resolved.settings.display.monitor.as_ref())
            .map(|monitor| monitor.as_str());
        let vsync_advice = shared::VsyncAdvice::from_context(shared::launcher_vsync_context(
            snapshot.wayland_mailbox,
            selected_monitor,
            current_monitor.as_deref(),
            &snapshot.connectors,
            |name| {
                monitors
                    .iter()
                    .find(|(m, _)| m.eq_ignore_ascii_case(name))
                    .and_then(|(_, hz)| *hz)
            },
        ));
        let items: Vec<SettingItem> = view::rows(entries, &groups, &group, &state.query).into_iter().map(|(entry, section)| {
            let mut item = view::setting(entry, &section, &own);
            if let Ok(loaded) = &snapshot.loaded {
                item.resettable = loaded.resettable.contains(&entry.key);
                if let Some(row) = loaded.graphics.iter().find(|row| row.entry.key == entry.key) {
                    view::graphics(&mut item, row);
                }
                let display = &loaded.resolved.settings.display;
                item.unavailable = match entry.key.as_str() {
                    "input.trigger_strength" => !loaded.resolved.settings.input.adaptive_triggers,
                    "input.light_bar_brightness" => loaded.resolved.settings.input.light_bar_level
                        != pengvin_loader::pad_effects::LightBarLevel::Custom,
                    "input.mouse_tune" | "input.mouse_sensitivity" | "input.mouse_aim_sensitivity" => !loaded.resolved.settings.input.keyboard_mouse,
                    "display.frame_generation" => display.fidelityfx().preset().is_none()
                        && display.frame_generation == crate::settings::FrameGeneration::Off,
                    "display.render_scale" => display.upscaler != pengvin_loader::resolution::Upscaler::Title,
                    "display.hdr_peak" | "display.hdr_ui_white" => !display.hdr,
                    "display.perf_hud_scale" | "display.perf_hud_alpha" | "display.perf_hud_corner" => {
                        display.perf_hud == pengvin_core::hud::Level::Off
                    }
                    // Mini has no panel behind its line.
                    "display.perf_hud_background" => {
                        matches!(display.perf_hud, pengvin_core::hud::Level::Off | pengvin_core::hud::Level::Mini)
                    }
                    "display.hud_config" => !display.hud,
                    "display.radiance_cache" => !display.load_ray_tracing
                        || display.ray_tracing == crate::settings::RayTracing::Off
                        || (display.ray_tracing == crate::settings::RayTracing::Custom && !display.ray_traced_lighting),
                    key @ ("display.ray_tracing" | "display.ray_traced_reflections" | "display.ray_traced_lighting" | "display.ray_traced_shadows") => {
                        view::ray_tracing_unavailable(key, display.load_ray_tracing, display.ray_tracing)
                    }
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
            if entry.key == shared::VSYNC
                && let Some(advice) = vsync_advice
            {
                item.help = s(advice.description());
                item.warn = item.on;
            }
            if let Some((from, to)) = settings::button_pair(&entry.key, entry.value.as_ref())
                && from != to
            {
                item.help = s(settings::button_line(&entry.title, to, &item.shown));
            }
            if entry.key == "display.monitor" {
                item.kind = pengvin_gui::SettingKind::Choice;
                item.open = monitors.is_empty() || (!item.text.is_empty() && !monitors.iter().any(|(m, _)| m == item.text.as_str()));
                item.help = s("");
                let labels = Self::monitor_labels(&monitors, &state.monitor_names);
                item.choices = strings(std::iter::once("Automatic").chain(labels.iter().map(String::as_str)));
                item.chosen = if item.text.is_empty() {
                    item.shown = s("Automatic");
                    0
                } else if let Some(i) = monitors.iter().position(|(name, _)| name == item.text.as_str()) {
                    // The closed row says what the open list says: the monitor's name, not its port.
                    item.shown = s(&labels[i]);
                    i as i32 + 1
                } else {
                    -1
                };
            }
            if item.open {
                item.choices = view::model(item.choices.iter().chain([s("Custom…")]).collect());
            }
            item
        }).filter(|item| !item.unavailable || item.here || item.key == app.get_focus_key()
            || matches!(item.key.as_str(), "display.frame_generation" | "input.key_binds" | "display.upscaler_quality")).collect();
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
        let changed = state.log_view != view;
        if changed {
            // Another log, search or level: the pane drops a selection made in the old text.
            app.set_log_source(app.get_log_source().wrapping_add(1));
            state.log_view = view;
        }
        let level = logs::LEVELS[state.level].1;
        let (item, text) = match &state.opened {
            Opened::None => (LogItem::default(), Some(String::new())),
            Opened::Live => (view::live_item(), Some(logs::shown(state.output.lines(), &query, level))),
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
                                    Err(error) => {
                                        ui.set_log_text(s(""));
                                        ui.set_log_status(s(format!("Couldn’t read log: {error}")));
                                    }
                                }
                            });
                        });
                    });
                }
                // Read again, the same view keeps its text until the lines arrive, and with it the pane's scroll.
                (item.unwrap_or_default(), changed.then(String::new))
            }
        };
        app.set_log(item);
        app.set_log_level(state.level as i32);
        if let Some(text) = text {
            app.set_log_text(s(text));
        }
    }

    fn show_output(&self) {
        let app = self.app();
        if app.get_setup_open() {
            let state = self.state.borrow();
            app.set_output(s(logs::shown(state.output.lines(), "", None)));
        }
        match app.get_page() {
            Page::Setup | Page::Updates | Page::Benchmark | Page::Dev => {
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
        app.set_benchmark_detail_scenes(view::model(Vec::new()));
        let mut report = match details::read(&path) {
            Ok(report) => report,
            Err(error) => {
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
        let rush = report.rush_hour.as_ref();
        let median = rush.and_then(|r| r.total.median_fps);
        app.set_benchmark_detail_fps(view::model(vec![
            fps("Median FPS", median, true),
            fps("Average FPS", measurements.mean_fps, median.is_none()),
            fps("1% low FPS", measurements.low_1_percent_fps, false),
            fps("Fastest 1% FPS", measurements.fastest_1_percent_fps.filter(|_| rush.is_none()), false),
            fps("0.1% low FPS", measurements.low_0_1_percent_fps, false),
            fps("Min FPS", measurements.min_fps, false),
        ].into_iter().filter(|stat| stat.value != details::NOT_RECORDED).collect()));
        let mut times = vec![
            frame("P5 frame time", measurements.p5_frame_ms),
            frame("P50 frame time", measurements.p50_frame_ms),
            frame("P95 frame time", measurements.p95_frame_ms),
            frame("P99 frame time", measurements.p99_frame_ms),
            frame("Max frame time", measurements.max_frame_ms),
        ];
        if let Some(rush) = rush {
            let scene = |item: &pengvin_core::measurement::rush_hour::Slice| RunScene {
                name: s(&item.name),
                time: s(format!("{}–{}", item.start_s, item.end_s)),
                median: s(fps_value(item.median_fps)),
                low: s(fps_value(item.low_1_percent_fps)),
                peak: s(frame_value(item.worst_frame_ms)),
                stalls: s(item.over_50_ms.to_string()),
            };
            app.set_benchmark_detail_scenes(view::model(rush.scenes.iter().map(scene).collect()));
            times.push(frame("Sim to present", rush.total.sim_to_present_p50_ms));
            for (key, count) in [("Over 50 ms", rush.total.over_50_ms), ("Over 100 ms", rush.total.over_100_ms)] {
                times.push(RunFact { label: s(key), value: s(count.to_string()) });
            }
            if let Some(bytes) = rush.peak_vram_bytes {
                report.system.push(details::Fact { label: "Peak VRAM", value: format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64) });
            }
        }
        app.set_benchmark_detail_frames(view::model(times.into_iter().filter(|fact| fact.value != details::NOT_RECORDED).collect()));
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
        let (commit, notes) = match &state.notices.check {
            Check::Available(offer) if !app.get_restart_offered() && state.activity != Activity::Updating => {
                (offer.commit.as_str(), offer.notes.as_str())
            }
            _ => ("", ""),
        };
        app.set_update_offer(s(commit));
        app.set_update_notes(s(notes));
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
            Activity::Reviewing => (Shown::Previewing, "Checking revisions…", "preview".to_owned()),
            Activity::Previewing => (Shown::Previewing, "Building preview…", "preview".to_owned()),
            Activity::Updating => (Shown::Updating, "Syncing with GitHub", "pengvin update".to_owned()),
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
            self.app().set_previous_builds(Default::default());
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
                    Ok(releases) => {
                        let builds = releases
                            .previous
                            .into_iter()
                            .map(|build| pengvin_gui::PreviousBuild {
                                id: s(&build.commit),
                                short: s(install::short(&build.commit)),
                                date: s(build.date),
                                subject: s(build.subject),
                            })
                            .collect();
                        app.app().set_previous_builds(view::model(builds));
                        releases.offer.map_or(Check::Current, Check::Available)
                    }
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
        self.start_job(activity, None);
    }

    fn start_job(&self, activity: Activity, restore: Option<String>) {
        self.flush_quick(false);
        let profile = {
            let mut state = self.state.borrow_mut();
            let without_mods = std::mem::take(&mut state.without_mods);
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
            (state.profile.clone(), state.gpus.get(state.gpu).map(|card| (card.vendor, card.device)), state.config.clone(), without_mods)
        };
        let (profile, gpu, config, without_mods) = profile;
        let experiments = self.experiments.borrow().clone();
        if activity == Activity::Playing
            && let Some((vendor, device)) = gpu
            && let Err(error) = self.state.borrow_mut().preferences.set_gpu(format!("{vendor:04x}:{device:04x}"))
        {
            self.app().set_message(s(error.message()));
        }
        let app = self.app();
        app.set_message(s(""));
        if activity == Activity::Updating {
            app.set_previous_builds(Default::default());
            self.start_update(restore.as_deref());
        }
        app.set_output(s(""));
        // A new job's output: the panes drop a selection made in the last one's.
        app.set_output_source(app.get_output_source().wrapping_add(1));
        self.show_activity();
        self.fill_notices();
        self.fill_quick_monitors();
        self.fill_steps();
        self.fill_logs();
        let reporter = reporter(&self.feed);
        match activity {
            Activity::Idle => {}
            Activity::Playing => work(move || {
                if let Some(session) = &experiments { session.stop_for_play(); }
                let flags = if without_mods { vec![settings::Flag::without_mods()] } else { Vec::new() };
                let _ = run::play(Asked { file: config, profile, flags }, gpu, &reporter);
                if let Some(session) = &experiments { session.resume(); }
                Done::Played
            }),
            Activity::SettingUp(step) => {
                app.set_checks_open(false);
                app.set_setup_open(true);
                work(move || {
                    let _watch = child::watch();
                    let asked = Asked {
                        file: config,
                        profile,
                        flags: Vec::new(),
                    };
                    let result = asked
                        .resolve()
                        .and_then(|resolved| setup::install(&resolved, &[step], "pengvin gui", &reporter));
                    Done::SetUp(step, result)
                });
            }
            Activity::Reviewing => {
                let builds = {
                    let mut state = self.state.borrow_mut();
                    state.dev.plan = None;
                    state.dev.folder = None;
                    state.dev.builds.clone()
                };
                self.fill_dev();
                work(move || Done::Reviewed(crate::dev_builds::Plan::resolve(&builds)));
            }
            Activity::Previewing => {
                let plan = self.state.borrow().dev.plan.clone();
                work(move || Done::Previewed(plan.ok_or_else(|| "Check revisions first".to_owned()).and_then(|plan| plan.build(&reporter))));
            }
            Activity::Updating => {
                app.set_page(Page::Updates);
                let (channel, clean_builds) = {
                    let state = self.state.borrow();
                    (state.notices.channel, state.preferences.clean_builds())
                };
                work(move || {
                    let _watch = child::watch();
                    Done::Updated(install::update(&reporter, channel, restore.as_deref(), clean_builds))
                });
            }
            Activity::Benchmarking => {
                app.set_page(Page::Benchmark);
                app.set_benchmark_status(s("Starting benchmark…"));
                work(move || {
                    if let Some(session) = &experiments { session.stop_for_play(); }
                    let ran = benchmark::run(config.as_deref(), profile.as_deref(), &reporter);
                    if let Some(session) = &experiments { session.resume(); }
                    Done::Benchmarked(ran)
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
                        run, status, path, ..
                    }) => {
                        let export = path
                            .as_ref()
                            .map_or_else(String::new, |path| format!(", export {}", short(path)));
                        state.output.line(&format!("benchmark {run}: {status}{export}"));
                        state.benchmark_report = path.as_ref().map(|_| "Report saved.");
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
                    Said::Event(Event::Ended { code, outcome, record, cause, .. }) => {
                        let outcome = pengvin_core::config::name(&outcome);
                        state.output.line(&format!("ended: {outcome} (exit {code}), record {}", short(&record)));
                        if let Some(cause) = cause {
                            state.output.line(&format!("GPU device lost: {}", cause.message()));
                        }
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
            self.fill_quick_monitors();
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
                Done::Reviewed(_) | Done::Previewed(_) if stopped => state.output.line("Cancelled"),
                Done::Reviewed(Ok(plan)) => {
                    state.dev.plan = Some(plan);
                    state.dev.folder = None;
                }
                Done::Previewed(Ok(folder)) => state.dev.folder = Some(folder),
                Done::Reviewed(Err(error)) | Done::Previewed(Err(error)) => {
                    state.output.line(&error);
                    app.set_message(s("Preview failed. See the build log."));
                }
                Done::Updated(Ok(updated)) => {
                    state.notices.check = Check::Current;
                    app.set_has_install(true);
                    app.set_has_shortcut(install::has_shortcut());
                    app.set_restart_offered(!install::runs_installed());
                    app.set_on_unstable(false);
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
        self.fill_quick_monitors();
        self.fill_steps();
        self.fill_benchmarks();
        self.fill_dev();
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

    fn window_event(&self, event: &winit::event::WindowEvent) {
        if matches!(event, winit::event::WindowEvent::Focused(true)) && self.state.borrow().pending_quick.is_empty() {
            self.refresh();
        }
    }

    fn queue_quick_write(self: &Rc<Self>, key: &'static str, value: Option<toml::Value>) {
        let token = {
            let mut state = self.state.borrow_mut();
            state.pending_quick.retain(|(existing, _)| *existing != key);
            state.pending_quick.push((key, value));
            state.quick_write_token += 1;
            state.quick_write_token
        };
        let weak = Rc::downgrade(self);
        slint::Timer::single_shot(std::time::Duration::from_secs(5), move || {
            if let Some(app) = weak.upgrade() && app.state.borrow().quick_write_token == token {
                app.flush_quick(true);
            }
        });
    }

    fn flush_quick(&self, refresh_after: bool) {
        if let Err(failure) = self.write_quick(refresh_after) {
            self.app().set_message(s(failure.message()));
        }
    }

    /// Writes the quick settings waiting, unless the launcher is busy: then they keep waiting.
    fn write_quick(&self, refresh_after: bool) -> Result<(), Failure> {
        let (file, profile, pending) = {
            let mut state = self.state.borrow_mut();
            if state.pending_quick.is_empty() {
                return Ok(());
            }
            let Some(snapshot) = state.snapshot.as_ref().filter(|s| state.activity == Activity::Idle && s.profile == state.profile) else {
                return Ok(());
            };
            let (file, profile) = (snapshot.file(), snapshot.profile.clone());
            state.quick_write_token += 1;
            let pending = std::mem::take(&mut state.pending_quick);
            (file, profile, pending)
        };
        let changes: Vec<(&str, Option<&toml::Value>)> = pending.iter().map(|(key, value)| (*key, value.as_ref())).collect();
        settings::write_all(&file, profile.as_deref(), &changes)?;
        self.app().set_message(s(""));
        if refresh_after {
            self.refresh_experiments();
            self.refresh();
        }
        Ok(())
    }

    fn write(&self, key: &str, value: Option<&toml::Value>) {
        let (file, profile) = {
            let state = self.state.borrow();
            let Some(snapshot) = state.snapshot.as_ref().filter(|s| state.activity == Activity::Idle && s.profile == state.profile) else {
                return;
            };
            (snapshot.file(), snapshot.profile.clone())
        };
        self.wrote(settings::write(&file, profile.as_deref(), key, value));
    }

    /// A preset pick sets every graphics setting: it waits for Apply under a question naming that.
    fn ask_preset(&self, preset: Preset) {
        let label = graphics_ui::preset_label(preset);
        let fill = graphics_ui::preset_fill(preset);
        let question = format!("Replace all {} graphics settings with the {label} preset?", fill.len() - 1);
        let profile = self.state.borrow().profile.clone();
        self.state.borrow_mut().confirming = Some((profile, fill));
        self.app().set_confirm(s(question));
    }

    fn accept_confirm(&self) {
        let fill = self.state.borrow_mut().confirming.take();
        self.app().set_confirm(s(""));
        let Some((profile, fill)) = fill else { return };
        let file = {
            let state = self.state.borrow();
            let Some(snapshot) = state.snapshot.as_ref().filter(|s| {
                state.activity == Activity::Idle && state.profile == profile && s.profile == profile
            }) else {
                drop(state);
                self.app().set_message(s("Preset not applied. Reopen the profile and try again."));
                return;
            };
            snapshot.file()
        };
        let changes: Vec<(&str, Option<&toml::Value>)> = fill.iter().map(|(key, value)| (*key, Some(value))).collect();
        self.wrote(settings::write_all(&file, profile.as_deref(), &changes));
    }

    /// The open profile as config.toml holds it now, with the quick settings picked a moment ago, the ones a busy
    /// launcher has not written yet too.
    fn profile_now(&self) -> Result<settings::Resolved, Failure> {
        self.write_quick(true)?;
        let state = self.state.borrow();
        // A pick back to the default has no flag. Only the monitor has one, and no file carries the monitor.
        let waiting = state
            .pending_quick
            .iter()
            .filter_map(|(key, value)| value.as_ref().map(|value| settings::Flag::set(&format!("{key}={value}"))))
            .collect::<Result<Vec<_>, _>>()?;
        settings::resolve(state.config.as_deref(), state.profile.as_deref(), &waiting)
    }

    fn cancel_confirm(&self) {
        self.state.borrow_mut().confirming = None;
        self.app().set_confirm(s(""));
    }

    fn reset_group(&self) {
        let (file, profile, keys) = {
            let state = self.state.borrow();
            let Some(snapshot) = state.snapshot.as_ref().filter(|s| state.activity == Activity::Idle && s.profile == state.profile) else {
                return;
            };
            (snapshot.file(), snapshot.profile.clone(), snapshot.reset(&state.group))
        };
        let changes: Vec<(&str, Option<&toml::Value>)> = keys.iter().map(|key| (key.as_str(), None)).collect();
        self.wrote(settings::write_all(&file, profile.as_deref(), &changes));
    }

    fn wrote(&self, result: Result<(), Failure>) {
        match result {
            Ok(()) => {
                self.app().set_message(s(""));
                self.refresh_experiments();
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
        if matches!(key, "discord.custom_icon" | "discord.custom_small_icon") {
            if !raw.starts_with("https://") && !raw.starts_with("http://") {
                return self.app().set_message(s("Enter a direct http:// or https:// image link."));
            }
            return self.write(key, Some(&toml::Value::String(raw.to_owned())));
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
        if key == "paths.saves"
            && let Some(folder) = settings::saves_folder(&pengvin_core::paths::Place::new(raw))
        {
            return self.write(key, Some(&toml::Value::String(folder.display().to_string())));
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
            // A graphics number is an f32: written at that width, not as its f64 widening.
            Ok(value) if key.starts_with("graphics.") => self.write(key, Some(&graphics_ui::shortest(&value))),
            Ok(value) => self.write(key, Some(&value)),
            Err(why) => self.app().set_message(s(format!("{key}: {why}"))),
        }
    }

    fn choose(&self, key: &str, index: usize) {
        let graphics = {
            let state = self.state.borrow();
            let loaded = state.snapshot.as_ref().and_then(|snapshot| snapshot.loaded.as_ref().ok());
            loaded.and_then(|loaded| loaded.graphics.iter().find(|row| row.entry.key == key)).map(|row| row.options().0)
        };
        if let Some(picks) = graphics {
            let Some(pick) = picks.get(index) else { return };
            let preset = (key == "graphics.preset").then(|| pick.value.clone()?.try_into::<Preset>().ok()).flatten();
            match preset {
                Some(preset) => self.ask_preset(preset),
                None => self.write(key, pick.value.as_ref()),
            }
            return;
        }
        if key == "display.monitor" {
            let selected = index.checked_sub(1).and_then(|i| self.state.borrow().monitors.get(i).map(|(name, _)| name.clone()));
            if index == 0 || selected.is_some() {
                self.write(key, selected.map(toml::Value::String).as_ref());
            }
            return;
        }
        if view::unset_choice(key).is_some() {
            let selected = index.checked_sub(1).and_then(|i| {
                let state = self.state.borrow();
                let entry = state.snapshot.as_ref().and_then(|snapshot| snapshot.entry(key))?;
                match &entry.shape {
                    pengvin_core::config::Shape::Choice { options, .. } => options.get(i).map(|option| option.value.clone()),
                    _ => None,
                }
            });
            if index == 0 || selected.is_some() {
                self.write(key, selected.as_ref());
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

    /// The cards found, best first; the one Play last ran on is picked if it is still here, else the best.
    fn show_gpus(&self, gpus: Vec<Adapter>) {
        let mut state = self.state.borrow_mut();
        let last = state.preferences.gpu().as_deref().and_then(parse_gpu);
        state.gpu = last.and_then(|ids| gpus.iter().position(|card| (card.vendor, card.device) == ids)).unwrap_or(0);
        let app = self.app();
        let pci_ids = std::fs::read_to_string("/usr/share/hwdata/pci.ids").or_else(|_| std::fs::read_to_string("/usr/share/misc/pci.ids")).ok();
        app.set_gpus(strings(gpus.iter().map(|card| gpu_label(card, pci_ids.as_deref()))));
        app.set_gpu(i32::try_from(state.gpu).unwrap_or(0));
        state.gpus = gpus;
    }

    fn remember_profile(&self) {
        self.cancel_confirm();
        let mut state = self.state.borrow_mut();
        let profile = state.profile.clone();
        if let Err(error) = state.preferences.set_profile(profile) {
            self.app().set_message(s(error.message()));
        }
        drop(state);
        self.refresh_experiments();
    }

    fn refresh_experiments(&self) {
        if self.experiments.borrow().is_some() && (self.lab().get_ready() || self.lab().get_checking() || self.lab().get_session().automatic) {
            self.lab().set_ready(false);
            self.lab().set_gpu(s(""));
            self.lab().set_experiments(ModelRc::default());
            self.dismiss_experiment_detail();
            self.experiment_command("refresh", "");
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
        self.flush_quick(false);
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
            state.revealed_achievements.clear();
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
        let saves = self.app().get_new_profile_own_saves().then(|| settings::profile_saves(name));
        match settings::add_profile(&file, name, saves.as_deref()) {
            Ok(()) => {
                self.state.borrow_mut().profile = Some(name.to_owned());
                self.remember_profile();
                self.app().set_new_profile_name(s(""));
                self.app().set_new_profile_own_saves(true);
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
        drop(state);
        self.close_experiments();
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
        state.notices.enabled = enabled;
        if switched {
            state.notices.channel = channel;
            state.notices.check = Check::Idle;
        }
        drop(state);
        if switched {
            self.app().set_previous_builds(Default::default());
            self.app().set_update_message(s(""));
            self.app().set_update_error(s(""));
        }
        if changed {
            self.check_updates(switched);
        }
        self.fill_notices();
    }

    fn wire(self: &Rc<Self>) {
        let me = self.clone();
        self.ui.global::<Ink>().on_popup_shown(move || {
            if !pengvin_gui::navigation::window_has_popup(me.ui.window()) {
                me.ui.global::<Ink>().set_active_popup(0);
                me.popup_timer.stop();
                return;
            }
            let weak = Rc::downgrade(&me);
            me.popup_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(32), move || {
                let Some(app) = weak.upgrade() else { return };
                if !pengvin_gui::navigation::window_has_popup(app.ui.window()) {
                    app.ui.global::<Ink>().set_active_popup(0);
                    app.popup_timer.stop();
                }
            });
        });
        self.wire_bindings();
        self.wire_transfer();
        self.wire_mods();
        let app = self.app();
        let me = self.clone();
        app.on_navigate(move |page| {
            if me.app().get_page() == Page::Bindings && me.app().get_bindings_dirty() {
                return me.app().set_message(s("Save or discard your key changes first."));
            }
            me.bindings.borrow_mut().take();
            me.state.borrow().log_search.store(true, Ordering::Relaxed);
            me.app().set_focus_key(s(""));
            me.app().set_checks_open(false);
            me.app().set_setup_open(false);
            me.app().set_achievements_open(false);
            me.app().set_fluxer_open(false);
            if me.app().get_page() == Page::Experiments {
                me.dismiss_experiment_detail();
            }
            me.app().set_page(page);
            if matches!(page, Page::Settings | Page::Experiments | Page::Profiles) {
                me.flush_quick(true);
            }
            match page {
                Page::Logs => me.fill_logs(),
                Page::Experiments => {
                    if me.state.borrow().preferences.experiments_seen() {
                        me.lab().invoke_browse();
                    } else {
                        me.lab().set_intro(true);
                        let saved = me.state.borrow_mut().preferences.mark_experiments_seen();
                        me.preference_saved(saved);
                    }
                }
                Page::Mods => me.fill_mods(None),
                Page::Captures => me.fill_captures(false),
                Page::Setup => me.show_output(),
                Page::Updates => {
                    me.show_output();
                    me.measure_space();
                }
                Page::Dev => {
                    me.fill_dev();
                    me.show_output();
                    me.list_pulls(false);
                }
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
        app.on_select_gpu(move |index| {
            let mut state = me.state.borrow_mut();
            state.gpu = usize::try_from(index).unwrap_or(0).min(state.gpus.len().saturating_sub(1));
            me.app().set_gpu(i32::try_from(state.gpu).unwrap_or(0));
        });
        let me = self.clone();
        app.on_select_monitor(move |index| {
            let index_usize = usize::try_from(index).unwrap_or(0);
            let detected = me.state.borrow().monitors.len();
            if index_usize <= detected {
                me.app().set_monitor(index);
                let selected = index_usize
                    .checked_sub(1)
                    .and_then(|i| me.state.borrow().monitors.get(i).map(|(name, _)| name.clone()));
                me.queue_quick_write("display.monitor", selected.map(toml::Value::String));
            }
        });
        let me = self.clone();
        app.on_select_console(move |index| {
            if !me.app().get_free() {
                return;
            }
            me.app().set_console_mode(index);
            let wanted = if index == 0 { "series-s" } else { "series-x" };
            let value = {
                let state = me.state.borrow();
                let entry = state.snapshot.as_ref().and_then(|snapshot| snapshot.entry("title.console"));
                entry.and_then(|entry| match &entry.shape {
                    pengvin_core::config::Shape::Choice { options, .. } => options
                        .iter()
                        .find(|option| option.value.as_str().is_some_and(|v| v.eq_ignore_ascii_case(wanted)))
                        .map(|option| option.value.clone()),
                    _ => None,
                })
            };
            if let Some(value) = value {
                me.queue_quick_write("title.console", Some(value));
            }
        });
        let me = self.clone();
        app.on_open_checks(move || {
            me.app().set_setup_open(false);
            me.app().set_checks_open(true);
        });
        let me = self.clone();
        app.on_open_setup(move || {
            me.app().set_checks_open(false);
            me.app().set_setup_open(true);
            me.show_output();
        });
        let me = self.clone();
        app.on_open_fluxer(move || {
            open(FLUXER_URL);
            if !me.state.borrow().preferences.fluxer_dismissed() {
                let saved = me.state.borrow_mut().preferences.dismiss_fluxer();
                me.preference_saved(saved);
            }
        });
        let me = self.clone();
        app.on_join_fluxer(move || {
            me.app().set_fluxer_open(false);
            open(FLUXER_URL);
            let saved = me.state.borrow_mut().preferences.dismiss_fluxer();
            me.preference_saved(saved);
        });
        let me = self.clone();
        app.on_dismiss_card_warning(move || {
            let warning = me.app().get_card_warning();
            me.app().set_card_warning(s(""));
            let saved = me.state.borrow_mut().preferences.dismiss_card(&warning);
            me.preference_saved(saved);
        });
        let me = self.clone();
        app.on_dismiss_fluxer_forever(move || {
            me.app().set_fluxer_open(false);
            let saved = me.state.borrow_mut().preferences.dismiss_fluxer();
            me.preference_saved(saved);
        });
        let me = self.clone();
        app.on_benchmark(move || me.start(Activity::Benchmarking));
        self.wire_experiments();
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
                Component::FsrMfg => Step::FsrMfg,
                Component::RayRegeneration => Step::RayRegeneration,
                Component::Dlss => Step::Dlss,
                Component::Dlssg => Step::Dlssg,
                Component::Xess => Step::Xess,
                Component::Xefg => Step::Xefg,
                Component::ApexNr => Step::ApexNr,
            }));
        });
        let me = self.clone();
        app.on_update(move || me.start(Activity::Updating));
        let me = self.clone();
        app.on_review_cleanup(move |which| me.review_cleanup(which));
        let me = self.clone();
        app.on_confirm_cleanup(move || me.confirm_cleanup());
        let me = self.clone();
        app.on_cancel_cleanup(move || me.cancel_cleanup());
        let me = self.clone();
        app.on_restore_build(move |index| {
            let _ = index;
            me.app().set_message(s("Restoring an older build is not supported by the GitHub installer."));
        });
        let me = self.clone();
        app.on_check_updates(move || me.check_updates(true));
        let me = self.clone();
        app.on_review_dev(move || me.start(Activity::Reviewing));
        let me = self.clone();
        app.on_build_dev(move || me.start(Activity::Previewing));
        let me = self.clone();
        app.on_search_pulls(move |query| me.search_pulls(&query));
        let me = self.clone();
        app.on_refresh_pulls(move || me.list_pulls(true));
        let me = self.clone();
        app.on_pick_pull(move |number| me.pick_pull(number));
        let me = self.clone();
        app.on_drop_pull(move |number| me.drop_pull(number));
        let me = self.clone();
        app.on_raise_pull(move |number| me.raise_pull(number));
        let me = self.clone();
        app.on_remove_shortcut(move || {
            match install::remove_shortcut() {
                Ok(()) => me.success("Shortcut removed.".to_owned()),
                Err(failure) => me.app().set_message(s(failure.message())),
            }
            me.app().set_has_shortcut(install::has_shortcut());
        });
        let me = self.clone();
        app.on_add_shortcut(move || {
            match install::add_shortcut() {
                Ok(()) => me.success("Shortcut added.".to_owned()),
                Err(failure) => me.app().set_message(s(failure.message())),
            }
            me.app().set_has_shortcut(install::has_shortcut());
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
            if unstable {
                me.app().set_unstable_updates(false);
                me.app().set_message(s("Unstable updates are not supported by the GitHub installer. Use Stable."));
                return;
            }
            if !me.app().get_free() || me.state.borrow().notices.channel == Channel::Stable {
                return;
            }
            let saved = me.state.borrow_mut().preferences.set_update_channel(Channel::Stable);
            me.preference_saved(saved);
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
        app.on_add_to_steam(move |title| {
            if !me.app().get_free() || me.app().get_adding_to_steam() {
                return;
            }
            let (config, profile, game) = {
                let state = me.state.borrow();
                let game = state.snapshot.as_ref().and_then(|snap| snap.loaded.as_ref().ok())
                    .and_then(|loaded| loaded.resolved.settings.game.as_deref()).map(Path::to_path_buf);
                (state.config.clone().unwrap_or_else(pengvin_core::paths::config_file), state.profile.clone(), game)
            };
            me.app().set_adding_to_steam(true);
            std::thread::spawn(move || {
                use install::steam::{Shortcut, Target};
                let target = if title { Target::Title } else { Target::Launcher };
                let result = Shortcut::new(target, &config, profile.as_deref(), game.as_deref()).and_then(|shortcut| shortcut.add());
                post(move |app| {
                    app.app().set_adding_to_steam(false);
                    app.app().set_message(s(match result {
                        Ok(()) => "Added to Steam; open Steam to see it in your library.".to_owned(),
                        Err(error) => format!("Could not add to Steam: {error:#}"),
                    }));
                });
            });
        });
        let me = self.clone();
        app.on_choose_path(move |key| me.pick(&key, &key));
        let me = self.clone();
        app.on_set_switch(move |key, on| me.write(&key, Some(&toml::Value::Boolean(on))));
        let me = self.clone();
        app.on_set_text(move |key, raw| me.set_text(&key, &raw));
        let me = self.clone();
        app.on_set_number(move |key, value| me.set_text(&key, &((f64::from(value) * 1e4).round() / 1e4).to_string()));
        let me = self.clone();
        app.on_choose(move |key, index| me.choose(&key, usize::try_from(index).unwrap_or(usize::MAX)));
        let me = self.clone();
        app.on_clear(move |key| me.write(&key, None));
        let me = self.clone();
        app.on_reset_group(move || me.reset_group());
        let me = self.clone();
        app.on_export_settings(move || me.open_export());
        let me = self.clone();
        app.on_import_settings(move || {
            if let Some(file) = pengvin_gui::pick_file("Import settings") {
                me.open_import(&file);
            }
        });
        let me = self.clone();
        app.on_import_saves(move || me.import_saves());
        let me = self.clone();
        app.on_accept_confirm(move || me.accept_confirm());
        let me = self.clone();
        app.on_cancel_confirm(move || me.cancel_confirm());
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
            // A monitor plugged in while the window kept focus shows up when another group is opened.
            me.read_monitors();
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
            me.browser_source_changed();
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
        app.on_open_achievements(move || {
            me.state.borrow_mut().revealed_achievements.clear();
            me.reload_achievements();
            me.app().set_achievements_edit(false);
            me.app().set_achievements_reset_confirm(false);
            me.app().set_achievements_reset_seconds(3);
            if !me.app().get_achievements_syncing() {
                me.app().set_achievements_populate_open(false);
                me.app().set_achievements_sync_error(s(""));
            }
            me.app().set_achievements_open(true);
        });
        let me = self.clone();
        app.on_close_achievements(move || {
            if me.app().get_achievements_syncing() {
                return;
            }
            me.state.borrow_mut().revealed_achievements.clear();
            me.app().set_achievements_reset_confirm(false);
            me.app().set_achievements_populate_open(false);
            me.app().set_achievements_sync_error(s(""));
            me.app().set_achievements_edit(false);
            me.app().set_achievements_open(false);
        });
        let me = self.clone();
        app.on_toggle_achievements_edit(move || {
            let next = !me.app().get_achievements_edit();
            me.app().set_achievements_edit(next);
            if !next {
                me.app().set_achievements_reset_confirm(false);
            }
        });
        let me = self.clone();
        app.on_toggle_achievement(move |id| {
            let id = id.to_string();
            let (profile, currently_unlocked) = {
                let st = me.state.borrow();
                let unlocked = st
                    .snapshot
                    .as_ref()
                    .and_then(|snap| snap.achievements.iter().find(|a| a.id == id))
                    .is_some_and(|a| a.unlocked);
                (st.profile.clone(), unlocked)
            };
            if let Err(error) = pengvin_core::achievements::set_unlocked_manual(profile.as_deref(), &id, !currently_unlocked) {
                return me.app().set_message(s(format!("Could not save achievements: {error}")));
            }
            me.reload_achievements();
        });
        let me = self.clone();
        app.on_reveal_achievement(move |id| {
            me.state.borrow_mut().revealed_achievements.insert(id.to_string());
            me.fill_achievements();
        });
        let me = self.clone();
        app.on_set_achievements_filter(move |idx| {
            me.state.borrow_mut().achievements_filter = idx;
            me.fill_achievements();
        });
        let me = self.clone();
        app.on_ask_reset_achievements(move || {
            me.app().set_achievements_reset_seconds(3);
            me.app().set_achievements_reset_confirm(true);
        });
        let me = self.clone();
        app.on_cancel_reset_achievements(move || {
            me.app().set_achievements_reset_confirm(false);
            me.app().set_achievements_reset_seconds(3);
        });
        let me = self.clone();
        app.on_confirm_reset_achievements(move || {
            let profile = me.state.borrow().profile.clone();
            if let Err(error) = pengvin_core::achievements::reset_profile(profile.as_deref()) {
                me.app().set_achievements_reset_confirm(false);
                return me.app().set_message(s(format!("Could not reset achievements: {error}")));
            }
            me.state.borrow_mut().revealed_achievements.clear();
            me.app().set_achievements_reset_confirm(false);
            me.app().set_achievements_reset_seconds(3);
            me.reload_achievements();
        });
        let me = self.clone();
        app.on_open_populate_achievements(move || {
            me.app().set_achievements_sync_error(s(""));
            me.app().set_achievements_populate_open(true);
        });
        let me = self.clone();
        app.on_cancel_populate_achievements(move || {
            if !me.app().get_achievements_syncing() {
                me.app().set_achievements_populate_open(false);
                me.app().set_achievements_sync_error(s(""));
            }
        });
        let me = self.clone();
        app.on_submit_populate_achievements(move |api_key| {
            if me.app().get_achievements_syncing() {
                return;
            }
            let key = api_key.to_string();
            let game_dir = me
                .state
                .borrow()
                .snapshot
                .as_ref()
                .and_then(|snap| snap.loaded.as_ref().ok())
                .and_then(|loaded| loaded.resolved.settings.game.as_deref())
                .map(Path::to_path_buf);
            me.app().set_achievements_sync_error(s(""));
            me.app().set_achievements_syncing(true);
            std::thread::spawn(move || {
                let res = crate::openxbl::fetch_and_populate(game_dir.as_deref(), &key);
                post(move |app| {
                    app.app().set_achievements_syncing(false);
                    match res {
                        Ok(_count) => {
                            app.app().set_achievements_api_key(s(""));
                            app.app().set_achievements_populate_open(false);
                            app.app().set_achievements_sync_error(s(""));
                            app.reload_achievements();
                        }
                        Err(err) => {
                            app.app().set_achievements_sync_error(s(err));
                        }
                    }
                });
            });
        });
        let me = self.clone();
        self.ui.window().on_winit_window_event(move |_, event| {
            pengvin_gui::controller::window_event(&me.ui, event);
            me.window_event(event);
            if me.app().get_page() == Page::Experiments && me.experiment_back(event) {
                return EventResult::PreventDefault;
            }
            EventResult::Propagate
        });
        let me = self.clone();
        self.ui.window().on_close_requested(move || {
            if me.app().get_page() == Page::Bindings && me.app().get_bindings_dirty() {
                me.app().set_message(s("Save or discard your key changes first."));
                return CloseRequestResponse::KeepWindowShown;
            }
            me.flush_quick(false);
            me.close_experiments();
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
    let card = |vendor, device, name: &str, integrated| Adapter { vendor, device, name: name.to_owned(), integrated, local_vram_mib: 0, preference: 0 };
    app.show_gpus(vec![
        card(0x1002, 0x744c, "AMD Radeon RX 7900 XTX (RADV NAVI31)", false),
        card(0x10de, 0x2487, "NVIDIA GeForce RTX 3060", false),
        card(0x1002, 0x13c0, "AMD Ryzen 9 9950X3D 16-Core Processor (RADV RAPHAEL_MENDOCINO)", true),
    ]);
    let pages = [
        ("home", Page::Home),
        ("profiles", Page::Profiles),
        ("settings", Page::Settings),
        ("logs", Page::Logs),
        ("captures", Page::Captures),
        ("updates", Page::Updates),
        ("benchmark", Page::Benchmark),
        ("experiments", Page::Experiments),
        ("mods", Page::Mods),
    ];
    for (name, page) in pages {
        app.app().set_page(page);
        if page == Page::Captures { app.fill_captures(true); }
        if page == Page::Mods { app.fill_mods_now(); }
        if page == Page::Benchmark {
            app.show_history(benchmark::history(&benchmark::folder()));
        }
        let path = folder.join(format!("{name}.png"));
        surface.save(&path)?;
        println!("{}", path.display());
    }
    app.app().set_page(Page::Settings);
    pengvin_gui::navigation::activate(&app.ui, "Import and export")?;
    let path = folder.join("settings-transfer.png");
    surface.save(&path)?;
    println!("{}", path.display());
    // The disk space card as an installed build shows it, and the dialog each Remove… opens.
    let restart_offered = app.app().get_restart_offered();
    app.app().set_has_install(true);
    app.app().set_restart_offered(false);
    app.measure_space_now();
    app.app().set_page(Page::Updates);
    for (name, which) in [("updates-space", None), ("cleanup-builds", Some(0)), ("cleanup-logs", Some(1))] {
        if let Some(which) = which {
            app.review_cleanup(which);
        }
        let path = folder.join(format!("{name}.png"));
        surface.save(&path)?;
        println!("{}", path.display());
        app.cancel_cleanup();
    }
    app.app().set_has_install(false);
    app.app().set_restart_offered(restart_offered);
    app.app().set_setup_open(true);
    let setup_path = folder.join("setup.png");
    surface.save(&setup_path)?;
    println!("{}", setup_path.display());
    app.app().set_setup_open(false);
    app.app().set_page(Page::Home);
    app.app().set_checks_open(true);
    let checks_path = folder.join("checks.png");
    surface.save(&checks_path)?;
    println!("{}", checks_path.display());
    // The same checks on a card with resizable BAR off and half its PCIe lanes.
    let short = crate::run::bus::Bus { vendor: 0x1002, window: 256 << 20, memory: Some(16 << 30), lanes: Some(8), narrowed: Some((8, 16)) };
    let swap = |bus| {
        let mut state = app.state.borrow_mut();
        let loaded = state.snapshot.as_mut().and_then(|snapshot| snapshot.loaded.as_mut().ok());
        loaded.map(|loaded| std::mem::replace(&mut loaded.bus, bus)).flatten()
    };
    let was = swap(Some(short));
    app.fill();
    let short_path = folder.join("checks-short-card.png");
    surface.save(&short_path)?;
    println!("{}", short_path.display());
    app.app().set_checks_open(false);
    let short_path = folder.join("home-short-card.png");
    surface.save(&short_path)?;
    println!("{}", short_path.display());
    app.app().set_checks_open(true);
    swap(was);
    app.fill();
    app.app().set_checks_open(false);
    app.app().set_fluxer_open(true);
    let fluxer_path = folder.join("fluxer.png");
    surface.save(&fluxer_path)?;
    println!("{}", fluxer_path.display());
    app.app().set_fluxer_open(false);
    // Home on a build from the unstable channel, with the moon.
    app.app().set_page(Page::Home);
    let was = app.app().get_on_unstable();
    app.app().set_on_unstable(true);
    let path = folder.join("home-unstable.png");
    surface.save(&path)?;
    println!("{}", path.display());
    app.app().set_on_unstable(was);
    // The new-profile form, open with a name typed in.
    app.app().set_page(Page::Profiles);
    app.app().set_new_profile_name(s("home"));
    let path = folder.join("profile-new.png");
    surface.save(&path)?;
    println!("{}", path.display());
    app.app().set_new_profile_name(s(""));
    app.app().set_page(Page::Experiments);
    app.lab().set_gpu(s("AMD Radeon RX 9070 XT"));
    app.lab().set_ready(true);
    app.lab().set_experiments(view::model(vec![
        pengvin_gui::RunOffer {
            key: s("1"),
            title: s("Shader cache comparison"),
            purpose: s("Shader preparation time"),
            estimate: s("~18 min"),
            facts: view::model(vec![
                experiments::fact("Source", "Build 1\nBuild 2"),
                experiments::fact("Shader cache", "Cold"),
                experiments::fact("Shares", "Shader compilation"),
            ]),
            ..Default::default()
        },
        pengvin_gui::RunOffer {
            key: s("2"),
            title: s("AMD GPU performance"),
            purpose: s("Average FPS, 1% low and frame times"),
            estimate: s("~7 min"),
            ..Default::default()
        },
    ]));
    surface.save(&folder.join("experiments.png"))?;
    pengvin_gui::navigation::activate(&app.ui, "Automatic runs")?;
    surface.save(&folder.join("experiments-confirm.png"))?;
    pengvin_gui::navigation::dismiss_popup(&app.ui);
    use pengvin_experiments::session::{
        Event, FrameProgress, Mode, Pace, Progress, RouteProgress, Stage,
    };
    app.experiment_event(Event::Progress {
        id: 1,
        device: false,
        title: "Shader cache comparison".into(),
        progress: Progress {
            stage: Stage::Benchmarking,
            mode: Mode::Performance,
            pass: 2,
            total: 2,
            elapsed: 134,
            stage_started: Some(37),
            shaders: None,
            frames: Some(FrameProgress {
                done: 3659,
                advanced: 134,
                pace: Some(Pace {
                    expected: 354,
                    route: Some(RouteProgress { permille: 200, advanced: 133 }),
                }),
            }),
        },
        tasks: None,
    });
    surface.save(&folder.join("experiments-running.png"))?;
    if let Some(export) = benchmark::exports(&benchmark::folder()).first() {
        app.show_details(&export.run_id);
        let path = folder.join("details.png");
        surface.save(&path)?;
        println!("{}", path.display());
    }
    Ok(())
}

/// The launcher's state around its window, wired to it and with the parts that never change filled in.
fn assemble(ui: AppWindow, preferences: Preferences, config: Option<PathBuf>, profile: Option<String>, group: Option<String>) -> Rc<App> {
    ui.global::<Ink>().set_theme(preferences.theme());
    let notices = Notices {
        enabled: preferences.notify_updates(),
        channel: preferences.update_channel(),
        check_id: 0,
        check: Check::Idle,
    };
    let (dev, dev_refused) = dev::Dev::load();
    let app = Rc::new(App {
        bindings: RefCell::default(),
        transfer: RefCell::default(),
        mods: RefCell::new(mods::Shelf::new(pengvin_core::paths::mods())),
        capture: RefCell::default(),
        ui,
        state: RefCell::new(State {
            config,
            profile,
            snapshot: None,
            reading: 0,
            activity: Activity::Idle,
            watch: None,
            job_id: 0,
            monitors: Vec::new(),
            monitor_names: std::collections::HashMap::new(),
            pending_quick: Vec::new(),
            quick_write_token: 0,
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
            gpus: Vec::new(),
            gpu: 0,
            closing: false,
            dev,
            confirming: None,
            achievements_filter: 0,
            revealed_achievements: std::collections::HashSet::new(),
            without_mods: false,
            space: space::Space::default(),
        }),
        feed: Arc::new(Feed::default()),
        update_timer: slint::Timer::default(),
        experiment_timer: slint::Timer::default(),
        popup_timer: slint::Timer::default(),
        experiment_shaders: Default::default(),
        experiments: RefCell::new(None),
        studio_data: Default::default(),
        settings: Rc::new(VecModel::default()),
    });
    APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
    app.wire();
    let shown = app.app();
    shown.set_fluxer_url(s(FLUXER_URL));
    shown.set_settings(ModelRc::from(app.settings.clone()));
    shown.set_log_levels(strings(logs::LEVELS.map(|(label, _)| label)));
    app.fill_dev();
    if let Some(refused) = dev_refused {
        shown.set_message(s(refused));
    }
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
    // A relative --config stays the same file for the threads that read and write it.
    let config = args.config.map(|file| std::path::absolute(&file).unwrap_or(file));
    let profile = args.profile.or_else(|| preferences.profile().filter(|name| {
        settings::resolve(config.as_deref(), None, &[]).is_ok_and(|base| base.profiles.contains(name))
    }));
    let app = assemble(ui, preferences, config, profile, args.group);
    let ui = app.app();
    if let Some(failure) = refused {
        ui.set_message(s(failure.message()));
    }
    app.show_activity();
    if args.screenshot.is_none() {
        std::thread::spawn(|| {
            let gpus = pengvin_gpu::vk::context::adapters();
            post(move |app| app.show_gpus(gpus));
        });
    }
    if let (Some(surface), Some(folder)) = (&surface, &args.screenshot) {
        let (config, profile) = { let state = app.state.borrow(); (state.config.clone(), state.profile.clone()) };
        app.state.borrow_mut().snapshot = Some(Snapshot::read_from(config.as_deref(), profile));
        app.fill();
        // Captures show settled frames: no opening, no transition caught halfway.
        app.ui.global::<Ink>().set_motion(false);
        app.ui.invoke_skip_intro();
        app.ui.show().map_err(failed)?;
        return screenshots(&app, surface, folder).map_err(|error| format!("{}: {error}", folder.display()));
    }
    app.refresh();
    app.check_updates(false);
    let show_fluxer = !app.state.borrow().preferences.fluxer_dismissed();
    if show_fluxer {
        app.ui.invoke_skip_intro();
        app.app().set_fluxer_open(true);
        app.ui.show().map_err(failed)?;
    } else {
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
    }
    let controllers = Rc::new(RefCell::new(None));
    let running = controllers.clone();
    let window = app.ui.as_weak();
    let startup = slint::spawn_local(async move {
        let Some(ui) = window.upgrade() else {
            return;
        };
        match pengvin_gui::controller::ControllerWorker::start(&ui).await {
            Ok(worker) => *running.borrow_mut() = Some(worker),
            Err(error) => tracing::warn!(%error, "launcher controller worker could not start"),
        }
    })
    .map_err(|error| error.to_string())?;
    let ran = slint::run_event_loop_until_quit().map_err(failed);
    app.close_experiments();
    startup.abort();
    drop(controllers.borrow_mut().take());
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
    fn shoulder_tabs_keep_dirty_bindings_and_running_jobs() {
        use pengvin_gui::{controller::Action, navigation::dispatch};
        let (surface, _folder, _file, app) = settings_window("", None, "Graphics");
        app.app().invoke_edit_bindings();
        settled(&surface);
        let row = app.app().get_binding_rows().row_data(0).unwrap();
        app.app().invoke_rebind(row.index, if row.choice == 1 { 2 } else { 1 });
        let mut pages = Vec::new();

        for action in [Action::PreviousTab, Action::NextTab, Action::Cancel] {
            dispatch(&app.ui, action);
            settled(&surface);
            pages.push(app.app().get_page());
        }
        let dirty = app.app().get_bindings_dirty();
        app.app().invoke_discard_bindings();
        app.state.borrow_mut().activity = Activity::Playing;
        app.app().set_activity(Shown::Playing);
        for action in [Action::PreviousTab, Action::Cancel] {
            dispatch(&app.ui, action);
            settled(&surface);
            pages.push(app.app().get_page());
        }

        assert_eq!(
            pages,
            [
                Page::Bindings,
                Page::Bindings,
                Page::Bindings,
                Page::Experiments,
                Page::Experiments
            ]
        );
        assert!(dirty);
        assert_eq!(app.state.borrow().activity, Activity::Playing);
        assert!(!app.state.borrow().closing);
    }

    #[test]
    fn an_override_pencil_brings_its_row_into_view() {
        let surface = pengvin_gui::Offscreen::new(1100, 700).expect("offscreen window");
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.toml");
        std::fs::write(&file, "[display]\nadvanced_graphics = true\n").unwrap();
        let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(folder.path().join("gui.json")), None, None, None);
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
    // Down the control column, just inside the left edge of its boxes and left of their text.
    const CONTROLS: u32 = WIDTH - 72 - 280 + 4;

    /// The heights at which a control box covers that column, below the header.
    fn control_boxes(surface: &pengvin_gui::Offscreen) -> Vec<u32> {
        let frame = settled(surface);
        let control = |pixel: &slint::Rgb8Pixel| (pixel.r, pixel.g, pixel.b) == (0x22, 0x1f, 0x23);
        (150..HEIGHT).filter(|y| control(&frame[(y * WIDTH + CONTROLS) as usize])).collect()
    }

    /// The launcher on its Settings page over a config file of its own, loaded on `profile` the way a refresh
    /// loads it.
    fn settings_window(config: &str, profile: Option<&str>, group: &str) -> (pengvin_gui::Offscreen, tempfile::TempDir, PathBuf, Rc<App>) {
        let surface = pengvin_gui::Offscreen::new(WIDTH, HEIGHT).expect("offscreen window");
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.toml");
        std::fs::write(&file, config).unwrap();
        let preferences = Preferences::fresh(folder.path().join("gui.json"));
        let app = assemble(AppWindow::new().unwrap(), preferences, None, profile.map(str::to_owned), Some(group.to_owned()));
        app.state.borrow_mut().config = Some(file.clone());
        refreshed(&app, &file);
        app.ui.global::<Ink>().set_motion(false);
        app.ui.invoke_skip_intro();
        app.ui.show().unwrap();
        app.app().set_page(Page::Settings);
        (surface, folder, file, app)
    }

    #[test]
    fn steam_buttons_select_separate_targets_and_wait_for_pending_writes() {
        let (surface, _folder, _file, app) = settings_window("game = '/title'", None, "General");
        let selected = Rc::new(RefCell::new(Vec::new()));
        let seen = selected.clone();
        app.app().on_add_to_steam(move |title| seen.borrow_mut().push(title));
        settled(&surface);

        pengvin_gui::navigation::activate(&app.ui, "Launcher").unwrap();
        pengvin_gui::navigation::activate(&app.ui, "Game").unwrap();

        assert_eq!(*selected.borrow(), [false, true]);
        app.app().set_adding_to_steam(true);
        settled(&surface);
        // Disabled actions leave the controller's navigation scope too.
        assert!(pengvin_gui::navigation::activate(&app.ui, "Launcher").is_err());
        assert!(pengvin_gui::navigation::activate(&app.ui, "Game").is_err());
        assert_eq!(*selected.borrow(), [false, true]);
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
    fn changing_upscaler_preserves_the_generator_and_no_upscaler_turns_it_off() {
        let deps = tempfile::tempdir().unwrap();
        let config = format!("[paths]\ndeps = {:?}\n[profile.a.display]\nupscaler = 'dlss'\n", deps.path());
        let (_surface, _folder, file, app) = settings_window(&config, Some("a"), "Graphics");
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
        assert_eq!(read("display.frame_generation").as_str(), Some("lite"));
        let multiplier = "display.frame_generation_frames";
        app.choose(multiplier, 4);
        refreshed(&app, &file);
        assert_eq!(read(multiplier).as_integer(), Some(6));
        pick("display.frame_generation", "fsr");
        {
            let state = app.state.borrow();
            let entry = state.snapshot.as_ref().unwrap().entry(multiplier).unwrap();
            let pengvin_core::config::Shape::Choice { options, .. } = &entry.shape else { panic!("multiplier") };
            assert_eq!(options.iter().map(|o| o.value.as_integer().unwrap()).collect::<Vec<_>>(), (2..=5).collect::<Vec<_>>());
            assert_eq!(entry.value.as_ref().and_then(toml::Value::as_integer), Some(5));
        }
        assert_eq!(read("display.frame_generation").as_str(), Some("fsr"));
        pick("display.upscaler", "off");
        assert_eq!(read("display.frame_generation").as_str(), Some("off"));
    }

    #[test]
    fn an_export_picks_by_group_or_one_setting_and_offers_nothing_of_this_computer() {
        let config = "game = '/g'\n[audio]\nmute = true\n[display]\nhdr = true\nvsync = true\nmonitor = 'DP-1'\n[driver]\nvulkan = 'radv'\n";
        let (_surface, _folder, _file, app) = settings_window(config, None, "Display");
        app.app().invoke_export_settings();
        let items = |app: &App| app.app().get_transfer_items().iter().collect::<Vec<_>>();
        let heading = |app: &App, group: &str| items(app).into_iter().find(|item| item.heading && item.group == group).unwrap();
        let all = app.app().get_transfer_picked();

        app.app().invoke_transfer_toggle(heading(&app, "Display"), false);
        let without_display = app.app().get_transfer_picked();
        app.app().invoke_transfer_expand("Display".into());
        let display: Vec<_> = items(&app).into_iter().filter(|item| !item.heading && item.group == "Display").collect();
        app.app().invoke_transfer_toggle(display.iter().find(|item| item.key == "display.hdr").unwrap().clone(), true);

        let keys: Vec<_> = display.iter().map(|item| item.key.to_string()).collect();
        assert!(keys.contains(&"display.hdr".to_owned()) && keys.contains(&"display.vsync".to_owned()), "{keys:?}");
        assert!(!keys.contains(&"display.monitor".to_owned()));
        assert!(!items(&app).iter().any(|item| item.key == "game" || item.key.starts_with("driver.")));
        assert_eq!(without_display, all - 2);
        assert!(heading(&app, "Display").some);
        assert_eq!(app.app().get_transfer_picked(), all - 1);
    }

    #[test]
    fn an_export_holds_a_quick_setting_a_run_keeps_from_being_written() {
        let (_surface, _folder, file, app) = settings_window("[audio]\nmute = true\n", None, "Display");
        app.state.borrow_mut().pending_quick.push(("title.console", Some("series-s".into())));
        app.state.borrow_mut().activity = Activity::Playing;

        let exported = settings::transfer::exported(&app.profile_now().unwrap());

        let value = |key: &str| exported.iter().find(|(name, _)| name == key).and_then(|(_, value)| value.as_str());
        assert_eq!(value("title.console"), Some("series-s"));
        assert_eq!(value("graphics.preset"), Some("series_s"), "the preset follows the console");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[audio]\nmute = true\n");
        assert_eq!(app.state.borrow().pending_quick.len(), 1, "it is still to be written");
    }

    #[test]
    fn an_export_stops_at_a_quick_setting_that_could_not_be_written() {
        let (_surface, _folder, file, app) = settings_window("", None, "Display");
        app.state.borrow_mut().pending_quick.push(("title.console", Some("series-s".into())));
        std::fs::write(&file, "title = 1\n").unwrap();

        app.app().invoke_export_settings();

        assert!(!app.app().get_transfer_open());
        assert!(!app.app().get_message().is_empty());
    }

    #[test]
    fn an_import_refused_during_a_run_keeps_its_picks() {
        let config = "[display]\nvsync = true\n";
        let (_surface, folder, file, app) = settings_window(config, None, "Display");
        let given = folder.path().join("given.toml");
        std::fs::write(&given, "settings = 'pengvin'\n[display]\nfullscreen = true\nhdr = true\n").unwrap();
        app.open_import(&given);
        app.app().invoke_transfer_expand("Display".into());
        let hdr = app.app().get_transfer_items().iter().find(|item| item.key == "display.hdr").unwrap();
        app.app().invoke_transfer_toggle(hdr, false);

        app.state.borrow_mut().activity = Activity::Playing;
        app.app().invoke_transfer_apply();
        assert!(app.app().get_transfer_open());
        assert!(!app.app().get_transfer_note().is_empty());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), config);

        app.state.borrow_mut().activity = Activity::Idle;
        app.app().invoke_transfer_apply();
        assert!(!app.app().get_transfer_open());
        assert_eq!(written(&file, None, "display.fullscreen"), Some(true.into()));
        assert_eq!(written(&file, None, "display.hdr"), None);
    }

    #[test]
    fn an_import_of_a_preset_takes_the_presets_values_over_the_profiles_own() {
        let config = "[graphics]\npreset = 'ps5_pro'\nlod_scale = 1.35\n[audio]\nmute = true\n";
        let (_surface, folder, file, app) = settings_window(config, None, "Graphics");
        let given = folder.path().join("given.toml");
        std::fs::write(&given, "settings = 'pengvin'\n[graphics]\npreset = 'ps5'\n").unwrap();

        app.open_import(&given);
        app.app().invoke_transfer_apply();

        assert_eq!(written(&file, None, "graphics.preset"), Some("ps5".into()));
        assert_eq!(written(&file, None, "graphics.lod_scale"), None, "the file's preset decides it");
        assert_eq!(written(&file, None, "audio.mute"), Some(true.into()), "a reset outside graphics still starts off");
    }

    #[test]
    fn an_import_writes_what_the_file_sets_and_with_all_picked_the_file_exactly() {
        let config = "[display]\nvsync = true\n[profile.a.display]\nhdr = true\n";
        let (_surface, folder, file, app) = settings_window(config, Some("a"), "Display");
        let given = folder.path().join("given.toml");
        std::fs::write(&given, "settings = 'pengvin'\n[display]\nfullscreen = true\n").unwrap();

        app.open_import(&given);
        assert!(app.app().get_transfer_open());
        app.app().invoke_transfer_cancel();
        app.app().invoke_transfer_apply();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), config, "a cancelled import writes nothing");

        // As offered: only what the file sets.
        app.open_import(&given);
        app.app().invoke_transfer_apply();
        assert_eq!(written(&file, Some("a"), "display.fullscreen"), Some(true.into()));
        assert_eq!(written(&file, Some("a"), "display.hdr"), Some(true.into()));
        assert_eq!(written(&file, Some("a"), "display.vsync"), None);

        // All picked: the settings the file leaves at default go back to it.
        std::fs::write(&given, "settings = 'pengvin'\n[display]\nfullscreen = false\n").unwrap();
        app.open_import(&given);
        app.app().invoke_transfer_all(true);
        app.app().invoke_transfer_apply();
        assert_eq!(written(&file, Some("a"), "display.fullscreen"), Some(false.into()));
        assert_eq!(written(&file, Some("a"), "display.hdr"), None);
        assert_eq!(written(&file, Some("a"), "display.vsync"), Some(false.into()), "the default, over the base file's value");
        assert_eq!(written(&file, None, "display.vsync"), Some(true.into()));
    }

    #[test]
    fn a_value_typed_for_one_profile_is_written_to_it_and_not_to_the_next() {
        let (surface, _folder, file, app) = settings_window("[profile.a]\n[profile.b]\n", Some("a"), "Display");
        // The one row a search for its key leaves.
        click(&app, SEARCH_FIELD);
        typed(&app, "display.output");
        assert_eq!(app.settings.iter().map(|item| item.key.to_string()).collect::<Vec<_>>(), ["display.output"]);

        // The choice box's last entry, Custom…, opens the value editor: the box clicked open, then picked with the
        // keys, as the list scrolls past the window.
        let choice = control_boxes(&surface)[0];
        click(&app, (CONTROLS as f32 + 100.0, (choice + 16) as f32));
        settled(&surface);
        for _ in 0..app.settings.row_data(0).unwrap().choices.row_count() {
            pressed(&app, slint::platform::Key::DownArrow.into());
        }
        pressed(&app, slint::platform::Key::Return.into());
        // The editor is the second control box down the control column, under the choice box.
        let boxes = control_boxes(&surface);
        let starts: Vec<u32> = boxes.iter().copied().filter(|y| !boxes.contains(&(y - 1))).collect();
        assert_eq!(starts.len(), 2, "the choice box and the editor under it: {starts:?}");
        let editor = (CONTROLS as f32 + 40.0, (starts[1] + 20) as f32);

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

    fn item(app: &App, key: &str) -> SettingItem {
        app.settings.iter().find(|item| item.key == key).unwrap_or_else(|| panic!("no row {key}"))
    }

    fn choices(item: &SettingItem) -> Vec<String> {
        item.choices.iter().map(|label| label.to_string()).collect()
    }

    #[test]
    fn light_bar_presets_preserve_custom_brightness() {
        let (_surface, _folder, file, app) = settings_window(
            "[input]\nlight_bar_brightness = 0.7\n",
            None,
            "Input",
        );
        let level = "input.light_bar_level";
        let color = "input.light_bar_color";
        let brightness = "input.light_bar_brightness";
        let pick = |key: &str, label: &str| {
            let index = choices(&item(&app, key)).iter().position(|v| v == label).unwrap();
            app.choose(key, index);
            refreshed(&app, &file);
        };
        pick(color, "Purple");
        pick(level, "50%");
        assert!(item(&app, brightness).unavailable);
        assert_eq!(written(&file, None, color), Some("purple".into()));
        assert_eq!(written(&file, None, level), Some("half".into()));
        pick(level, "Custom");
        assert!(!item(&app, brightness).unavailable);
        assert_eq!(written(&file, None, brightness), Some(0.7.into()));
    }

    #[test]
    fn the_monitor_row_offers_the_monitors_last_reported() {
        let (_surface, _folder, file, app) = settings_window("[display]\nmonitor = \"HDMI-1\"\n", None, "Display");
        let monitor = |name: &str| (name.to_owned(), Some(60));

        let names = || std::collections::HashMap::from([("DP-3".to_owned(), "Desk".to_owned())]);
        app.show_monitors(vec![monitor("DP-3"), monitor("HDMI-1")], names);
        let row = item(&app, "display.monitor");
        assert_eq!(choices(&row), ["Automatic", "Desk", "HDMI-1"]);
        assert_eq!(row.chosen, 2);

        // The file's monitor unplugged: it is no longer offered, and a name can be typed instead.
        app.show_monitors(vec![monitor("DP-3")], names);
        let row = item(&app, "display.monitor");
        assert_eq!(choices(&row), ["Automatic", "Desk", "Custom…"]);
        assert_eq!(row.chosen, -1);

        app.choose("display.monitor", 1);
        assert_eq!(written(&file, None, "display.monitor"), Some("DP-3".into()));
    }

    #[test]
    fn the_closed_monitor_row_names_the_monitor_not_its_port() {
        let (_surface, _folder, _file, app) = settings_window("[display]\nmonitor = \"DP-3\"\n", None, "Display");
        let monitor = |name: &str| (name.to_owned(), Some(60));

        let names = || std::collections::HashMap::from([("DP-3".to_owned(), "M27QA".to_owned())]);
        app.show_monitors(vec![monitor("DP-3"), monitor("HDMI-1")], names);
        let row = item(&app, "display.monitor");
        assert_eq!(choices(&row), ["Automatic", "M27QA", "HDMI-1"]);
        assert_eq!((row.shown.as_str(), row.chosen), ("M27QA", 1));
    }

    #[test]
    fn the_performance_overlay_look_rows_offer_percent_steps_and_write_them_as_typed() {
        let (_surface, _folder, file, app) = settings_window(
            "[display]\nperf_hud = \"full\"\nperf_hud_alpha = 0.8\nperf_hud_background = 0.5\nperf_hud_scale = 1.1\n",
            None,
            "Overlays",
        );

        let cases = [
            ("display.perf_hud_alpha", 20, "Level default", "100%", "80%", 15),
            ("display.perf_hud_background", 21, "0%", "100%", "50%", 10),
            ("display.perf_hud_scale", 31, "50%", "200%", "110%", 12),
        ];
        for (key, count, first, last, shown, chosen) in cases {
            let row = item(&app, key);
            let labels = choices(&row);
            assert_eq!(row.kind, pengvin_gui::SettingKind::Choice, "{key}");
            assert_eq!(
                (labels.len(), labels.first().map(String::as_str), labels.last().map(String::as_str)),
                (count, Some(first), Some(last)),
                "{key}"
            );
            assert_eq!((row.shown.as_str(), row.chosen), (shown, chosen), "{key}");
        }

        for (key, label, value) in [
            ("display.perf_hud_alpha", "65%", 0.65),
            ("display.perf_hud_background", "25%", 0.25),
            ("display.perf_hud_scale", "175%", 1.75),
        ] {
            let index = choices(&item(&app, key)).iter().position(|shown| shown == label).unwrap();
            app.choose(key, index);
            refreshed(&app, &file);
            assert_eq!(written(&file, None, key), Some(toml::Value::Float(value)), "{key}");
            assert_eq!(item(&app, key).shown.as_str(), label, "{key}");
        }
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("perf_hud_alpha = 0.65\n"), "{text}");
        assert!(text.contains("perf_hud_background = 0.25\n"), "{text}");
        assert!(text.contains("perf_hud_scale = 1.75\n"), "{text}");

        app.choose("display.perf_hud_alpha", 0);
        refreshed(&app, &file);
        assert_eq!(written(&file, None, "display.perf_hud_alpha"), None);
        let alpha = item(&app, "display.perf_hud_alpha");
        assert_eq!((alpha.shown.as_str(), alpha.chosen), ("Level default", 0));
        assert!(!std::fs::read_to_string(&file).unwrap().contains("perf_hud_alpha"));
    }

    const LAYERS: &str = "[display]\nadvanced_graphics = true\n[graphics]\nlocal_shadow_quality = \"ultra\"\nlod_scale = 1.35\n\
        [profile.p.graphics]\nvrs_enabled = false\n";

    #[test]
    fn graphics_rows_show_what_the_open_layer_leaves_and_when_it_applies() {
        let (_surface, _folder, _file, app) = settings_window(LAYERS, Some("p"), "Graphics");

        // Inherited from the base file: the first entry is picked, and the value in effect is warned about.
        let inherited = item(&app, "graphics.local_shadow_quality");
        assert_eq!(inherited.kind, pengvin_gui::SettingKind::Choice);
        assert_eq!(choices(&inherited), ["Ultra *", "Low", "Medium", "High", "Ultra"]);
        assert_eq!((inherited.chosen, inherited.here, inherited.open), (0, false, false));
        assert!(!inherited.problem.is_empty());
        // An optional switch can be left unset.
        let own = item(&app, "graphics.vrs_enabled");
        assert_eq!(choices(&own), ["Off *", "Off", "On"]);
        assert_eq!((own.chosen, own.here), (1, true));
        assert!(own.problem.is_empty());
        // A multiplier is a list of percents, its inherited value among them.
        let number = item(&app, "graphics.lod_scale");
        assert_eq!((number.kind, number.shown.as_str()), (pengvin_gui::SettingKind::Choice, "135% *"));
        assert_eq!(item(&app, "graphics.motion_blur_limit").placeholder, "16 *");

        let mut sections: Vec<String> = app.settings.iter().map(|item| item.section.to_string()).collect();
        sections.dedup();
        let mut expected = vec!["Preset", "Upscaling", "Frame generation", "Ray tracing", "Detail", "Effects", "Advanced"];
        expected.extend(graphics_ui::GROUPS[1..].iter().map(|group| group.title));
        assert_eq!(sections, expected);
        let listed: Vec<String> = app.settings.iter().map(|item| item.key.to_string()).filter(|key| key.starts_with("graphics.")).collect();
        // The graphics settings the table places in a main section lead, in its order; the advanced ones follow.
        let main = ["graphics.preset", "graphics.lod_scale", "graphics.grass_lod", "graphics.motion_blur", "graphics.motion_blur_scale"];
        let mut expected: Vec<&str> = main.to_vec();
        expected.extend(graphics_ui::KEYS.iter().copied().filter(|key| !main.contains(key)));
        assert_eq!(listed, expected);

        for key in graphics_ui::KEYS {
            let note = if main[1..].contains(key) { "" } else { graphics_ui::NEXT_LAUNCH };
            assert_eq!(item(&app, key).section_note.as_str(), note, "{key}");
        }
        assert!(item(&app, "display.upscaler").section_note.is_empty());

        // The Profiles page lists the base values the same way.
        let base = Snapshot::read_from(app.state.borrow().config.as_deref(), None);
        let listed = view::overrides(&base);
        let value = |key: &str| listed.iter().find(|row| row.key == key).map(|row| row.value.to_string());
        assert_eq!(value("graphics.lod_scale").as_deref(), Some("135%"));
    }

    #[test]
    fn an_unset_graphics_row_names_the_value_it_takes_and_follows_the_preset_and_profile() {
        const STREAMING: &str = "graphics.texture_streaming_quality";
        let (_surface, _folder, file, app) = settings_window("[display]\nadvanced_graphics = true\n[profile.p]\n", Some("p"), "Graphics");
        let note = |key: &str| {
            let state = app.state.borrow();
            let loaded = state.snapshot.as_ref().unwrap().loaded.as_ref().unwrap();
            loaded.graphics.iter().find(|row| row.entry.key == key).unwrap().source_note()
        };
        let pick = |key: &str, label: &str| {
            let index = choices(&item(&app, key)).iter().position(|listed| listed == label);
            app.choose(key, index.unwrap_or_else(|| panic!("{key} does not offer {label}")));
            app.accept_confirm();
            refreshed(&app, &file);
        };

        let vehicles = || item(&app, "graphics.vehicle_hd_count").placeholder.to_string();
        assert_eq!((item(&app, STREAMING).shown.as_str(), vehicles().as_str()), ("Medium *", "2 *"));
        let console = note(STREAMING);
        assert!(!console.is_empty() && item(&app, STREAMING).help.contains(&console));

        // Another preset, once applied, sets every row to its value.
        assert!(item(&app, "graphics.preset").problem.is_empty());
        app.choose("graphics.preset", 0);
        assert_eq!(written(&file, Some("p"), "graphics.preset"), None, "nothing is written before Apply");
        pick("graphics.preset", "Xbox Series S");
        let warned = graphics_ui::warning("graphics.preset", Some(&"series_s".into()));
        assert_eq!(Some(item(&app, "graphics.preset").problem.as_str()), warned);
        assert_eq!(item(&app, "graphics.preset").shown.as_str(), "Xbox Series S");
        let low = item(&app, STREAMING);
        assert_eq!((low.shown.as_str(), low.here), ("Low", true));
        assert_eq!(written(&file, Some("p"), STREAMING), Some("low".into()));
        assert_eq!(item(&app, "graphics.vehicle_hd_count").text.as_str(), "0");
        assert!(note(STREAMING).is_empty());

        // A row moved off the preset's value names the preset custom.
        pick(STREAMING, "High");
        assert_eq!(item(&app, "graphics.preset").shown.as_str(), "Custom Xbox Series S");

        // The same value picked by name is set, not inherited, and carries no note.
        pick(STREAMING, "Low");
        let set = item(&app, STREAMING);
        assert_eq!((set.shown.as_str(), set.here), ("Low", true));
        assert_eq!(written(&file, Some("p"), STREAMING), Some("low".into()));
        assert!(note(STREAMING).is_empty() && !set.help.contains('*'));
        pick(STREAMING, "Low *");
        assert_eq!(written(&file, Some("p"), STREAMING), None);

        // The base profile has its own preset.
        app.select_profile(0);
        refreshed(&app, &file);
        assert_eq!((item(&app, STREAMING).shown.as_str(), vehicles().as_str()), ("Medium *", "2 *"));
    }

    #[test]
    fn a_row_offers_a_reset_only_where_removing_its_key_changes_the_value() {
        // (case, file, profile, set here, resettable)
        let cases = [
            ("the default, written", "[audio]\nmute = false\n", None, true, false),
            ("off the default", "[audio]\nmute = true\n", None, true, true),
            ("not written", "", None, false, false),
            ("the base file's value, in a profile", "[audio]\nmute = true\n[profile.p.audio]\nmute = true\n", Some("p"), true, false),
            ("off the base file's value", "[audio]\nmute = true\n[profile.p.audio]\nmute = false\n", Some("p"), true, true),
            ("the default under a base that sets none", "[profile.p.audio]\nmute = false\n", Some("p"), true, false),
        ];
        let (_surface, _folder, file, app) = settings_window("", None, "General");
        for (case, config, profile, here, resettable) in cases {
            std::fs::write(&file, config).unwrap();
            app.state.borrow_mut().profile = profile.map(str::to_owned);
            refreshed(&app, &file);
            let row = item(&app, "audio.mute");
            assert_eq!((row.here, row.resettable), (here, resettable), "case {case}");
        }
    }

    #[test]
    fn a_preset_pick_leaves_nothing_to_reset_until_a_value_moves_off_it() {
        const STREAMING: &str = "graphics.texture_streaming_quality";
        // The advanced rows shown from the base file, so the profile sets nothing but what the test picks.
        let (_surface, _folder, file, app) = settings_window("[display]\nadvanced_graphics = true\n[profile.p]\n", Some("p"), "Graphics");
        let pick = |key: &str, label: &str| {
            let index = choices(&item(&app, key)).iter().position(|listed| listed == label);
            app.choose(key, index.unwrap_or_else(|| panic!("{key} does not offer {label}")));
            app.accept_confirm();
            refreshed(&app, &file);
        };
        let resettable = || -> Vec<String> {
            app.settings.iter().filter(|row| row.resettable).map(|row| row.key.to_string()).collect()
        };

        // The console's own preset: every key written, none a reset would change.
        pick("graphics.preset", "Xbox Series X");
        assert!(graphics_ui::KEYS.iter().all(|key| item(&app, key).here));
        assert_eq!(resettable(), Vec::<String>::new());
        assert!(!app.app().get_group_reset());

        // Another preset: only its own row differs from what removing it leaves.
        pick("graphics.preset", "Xbox Series S");
        assert_eq!(resettable(), ["graphics.preset"]);
        assert!(app.app().get_group_reset());

        // A row moved off the preset's value offers a reset too, and one moved back does not.
        pick(STREAMING, "High");
        assert_eq!(resettable(), ["graphics.preset", STREAMING]);
        pick(STREAMING, "Low");
        assert_eq!(resettable(), ["graphics.preset"]);
    }

    #[test]
    fn a_graphics_pick_is_written_to_the_open_profile_and_the_first_entry_removes_it() {
        let (_surface, _folder, file, app) = settings_window(LAYERS, Some("p"), "Graphics");
        let cases: [(&str, usize, Option<toml::Value>); 5] = [
            ("graphics.local_shadow_quality", 2, Some("medium".into())),
            ("graphics.local_shadow_quality", 0, None),
            ("graphics.vrs_enabled", 2, Some(true.into())),
            ("graphics.vrs_enabled", 0, None),
            ("graphics.preset", 0, Some("series_s".into())),
        ];
        for (key, index, want) in cases {
            app.choose(key, index);
            app.accept_confirm();
            assert_eq!(written(&file, Some("p"), key), want, "{key} entry {index}");
            refreshed(&app, &file);
        }
        assert_eq!(written(&file, None, "graphics.local_shadow_quality"), Some("ultra".into()));
    }

    #[test]
    fn a_number_typed_for_a_graphics_setting_is_written_as_typed() {
        let (_surface, _folder, file, app) = settings_window("", None, "Graphics");
        app.set_text("graphics.lod_scale", " 1.35 ");
        assert_eq!(written(&file, None, "graphics.lod_scale"), Some(1.35.into()));
        refreshed(&app, &file);
        app.set_text("graphics.lod_scale", "inf");
        assert_eq!(written(&file, None, "graphics.lod_scale"), Some(1.35.into()));
        app.set_text("graphics.lod_scale", "");
        assert_eq!(written(&file, None, "graphics.lod_scale"), None);
    }

    #[test]
    fn regaining_focus_and_the_end_of_a_run_read_the_file_again() {
        use slint::winit_030::winit::event::WindowEvent as Winit;
        let (_surface, _folder, _file, app) = settings_window("", None, "Graphics");
        let reading = || app.state.borrow().reading;
        let before = reading();
        app.window_event(&Winit::Focused(false));
        assert_eq!(reading(), before);
        app.window_event(&Winit::Focused(true));
        assert_eq!(reading(), before + 1);
        app.state.borrow_mut().activity = Activity::Playing;
        app.finished(Done::Played, false, false);
        assert_eq!(reading(), before + 2);
    }

    #[test]
    fn a_read_on_focus_keeps_the_log_on_screen_and_another_log_replaces_it() {
        use slint::winit_030::winit::event::WindowEvent as Winit;
        let logs = tempfile::tempdir().unwrap();
        let [shown, other] = ["a.log", "b.log"].map(|name| logs.path().join(name));
        for path in [&shown, &other] {
            std::fs::write(path, "a line\n").unwrap();
        }
        let config = format!("[paths]\nlogs = {:?}\n", logs.path());
        let (_surface, _folder, file, app) = settings_window(&config, None, "General");
        let open = |path: &Path| {
            app.app().invoke_open_log(LogItem { path: s(path.to_string_lossy()), ..LogItem::default() });
        };
        app.app().set_page(Page::Logs);
        app.fill_logs();
        open(&shown);
        // The read runs off the UI thread and no event loop delivers it here, so its result is set by hand.
        app.app().set_log_text(s("a line"));
        let source = app.app().get_log_source();

        app.window_event(&Winit::Focused(true));
        let reading = app.state.borrow().reading;
        app.loaded(reading, Snapshot::read_from(Some(&file), None));
        assert_eq!(app.app().get_log().path, shown.to_string_lossy().as_ref());
        assert_eq!((app.app().get_log_text().as_str(), app.app().get_log_source()), ("a line", source));

        open(&other);
        assert_eq!(app.app().get_log().path, other.to_string_lossy().as_ref());
        assert_eq!(app.app().get_log_text(), "");
    }

    #[test]
    fn a_read_keeps_a_draft_and_shows_an_outside_change_in_the_other_fields() {
        let (surface, _folder, file, app) = settings_window("", None, "Graphics");
        click(&app, SEARCH_FIELD);
        typed(&app, "graphics.manual_mip_bias");
        assert_eq!(app.settings.row_count(), 1);
        let field = (CONTROLS as f32 + 40.0, (control_boxes(&surface)[0] + 20) as f32);

        // A draft survives a read that finds another key changed.
        click(&app, field);
        typed(&app, "1.5");
        settings::write(&file, None, "graphics.grass_lod", Some(&2.0.into())).unwrap();
        refreshed(&app, &file);
        pressed(&app, slint::platform::Key::Return.into());
        assert_eq!(written(&file, None, "graphics.manual_mip_bias"), Some(1.5.into()));
        refreshed(&app, &file);
        settled(&surface);

        // The same field, edited before, follows what another writer saved since.
        settings::write(&file, None, "graphics.manual_mip_bias", Some(&2.0.into())).unwrap();
        refreshed(&app, &file);
        settled(&surface);
        pressed(&app, slint::platform::Key::End.into());
        typed(&app, "5");
        pressed(&app, slint::platform::Key::Return.into());
        assert_eq!(written(&file, None, "graphics.manual_mip_bias"), Some(25.0.into()));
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
        assert!(found.iter().all(|(_, section)| section.starts_with("Display · ") || section.starts_with("Overlays · ")), "{found:?}");
        assert!(found.iter().any(|(key, section)| key == "display.perf_hud" && section == "Overlays · Performance overlay"), "{found:?}");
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

    #[test]
    fn launcher_vsync_row_warns_when_enabled_on_wayland_mailbox_or_non_vrr() {
        let _surface = pengvin_gui::Offscreen::new(1100, 700).expect("offscreen window");
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.toml");
        let app = assemble(AppWindow::new().unwrap(), Preferences::fresh(folder.path().join("gui.json")), None, None, None);
        app.state.borrow_mut().group = "Display".to_owned();
        app.app().set_page(Page::Settings);

        let fixed = pengvin_linux::drm::ConnectorInfo {
            name: "HDMI-A-1".into(),
            vrr_capable: Some(false),
            refresh_hz: Some(60),
        };
        let vrr = pengvin_linux::drm::ConnectorInfo {
            name: "DP-1".into(),
            vrr_capable: Some(true),
            refresh_hz: Some(144),
        };
        let cases = [
            ("VRR without Wayland mailbox, VSync on", true, false, vec![vrr.clone()], false, false),
            ("Wayland mailbox + fixed 60 Hz, VSync off", false, true, vec![fixed.clone()], true, false),
            ("Wayland mailbox + fixed 60 Hz, VSync on", true, true, vec![fixed.clone()], true, true),
            ("fixed 60 Hz only, VSync on", true, false, vec![fixed.clone()], true, true),
            ("Wayland mailbox only, VSync on", true, true, vec![vrr.clone()], true, true),
        ];
        for (case, vsync, wl_mailbox, connectors, expect_not_rec, expect_warn) in cases {
            std::fs::write(&file, format!("[display]\nvsync = {vsync}\n")).unwrap();
            let mut snap = Snapshot::read_from(Some(&file), None);
            snap.wayland_mailbox = wl_mailbox;
            snap.connectors = connectors;
            app.state.borrow_mut().snapshot = Some(snap);
            app.fill_settings();
            let row = app
                .settings
                .iter()
                .find(|item| item.key == shared::VSYNC)
                .expect("display.vsync row");
            assert_eq!(row.help.starts_with("Not recommended:"), expect_not_rec, "{case}: help={:?}", row.help);
            assert_eq!(row.warn, expect_warn, "{case}: warn");
        }
    }
}

#[cfg(test)]
mod gpu_tests {
    use super::{Adapter, gpu_label};

    #[test]
    fn a_card_is_named_by_its_model_and_an_integrated_one_by_its_pci_name() {
        let card = |vendor, device, name: &str, integrated| Adapter { vendor, device, name: name.to_owned(), integrated, local_vram_mib: 0, preference: 0 };
        let ids = "1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t13c0  Granite Ridge [Radeon 610M]\n\t\t1043 8877  Board\n\t744c  Navi 31\n10de  NVIDIA Corporation\n\t13c0  Other\n";
        assert_eq!(gpu_label(&card(0x1002, 0x744c, "AMD Radeon RX 7900 XTX (RADV NAVI31)", false), Some(ids)), "RX 7900 XTX");
        assert_eq!(gpu_label(&card(0x10de, 0x2487, "NVIDIA GeForce RTX 3060", false), Some(ids)), "RTX 3060");
        let igpu = card(0x1002, 0x13c0, "AMD Ryzen 9 9950X3D 16-Core Processor (RADV RAPHAEL_MENDOCINO)", true);
        assert_eq!(gpu_label(&igpu, Some(ids)), "Radeon 610M");
        assert_eq!(gpu_label(&igpu, None), "Integrated graphics");
        assert_eq!(super::pci_name(ids, 0x1002, 0x744c).as_deref(), Some("Navi 31"));
        assert_eq!(super::pci_name(ids, 0x1002, 0x1234), None);
    }
}
