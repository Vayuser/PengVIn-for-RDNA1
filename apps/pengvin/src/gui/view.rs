use std::path::{Path, PathBuf};
use std::time::SystemTime;

use pengvin_core::config::{Entry, Shape, Source};
use pengvin_gui::slint::{Color, ModelRc, SharedString, VecModel};
use pengvin_gui::{
    CheckAction, CheckItem, Component, LogItem, Mark, Override, Place, ProfileItem, SettingItem, SettingKind, StepItem,
    StepState,
};

use crate::install::{self, Installed};
use crate::revision;
use crate::run::Outcome;
use crate::run::driver::{self, Driver};
use crate::run::failure::Failure;
use crate::run::plan::Plan;
use crate::run::record::{self, Last};
use crate::settings::{self, Resolved};
use crate::setup::{self, State as Kept, Status, Step};

use super::logs;

const PROFILE_COLOURS: [u32; 6] = [0xdc1a43, 0x7d8cff, 0x4cc38a, 0xffb02e, 0xf2413f, 0xb4abae];

pub struct Loaded {
    pub resolved: Resolved,
    pub entries: Vec<Entry>,
    pub plan: Result<Plan, Vec<Failure>>,
    pub driver: Driver,
    pub components: [Status; 2],
    pub last: Option<Last>,
}

pub struct Snapshot {
    pub profile: Option<String>,
    pub loaded: Result<Loaded, Failure>,
    pub installed: Option<Installed>,
    pub runs_installed: bool,
    pub managed: bool,
}

impl Snapshot {
    pub fn read(profile: Option<String>) -> Self {
        let loaded = settings::resolve(None, profile.as_deref(), &[]).map(|resolved| {
            let driver = Driver::choose(&resolved.settings, &driver::gpus());
            Loaded {
                entries: resolved.entries(),
                plan: Plan::new(resolved.settings.clone(), &resolved.file),
                components: setup::status(&resolved.settings, &driver),
                last: record::last(&resolved.settings.paths.logs),
                driver,
                resolved,
            }
        });
        Self {
            profile,
            loaded,
            installed: install::installed(),
            runs_installed: install::runs_installed(),
            managed: install::managed(),
        }
    }

    pub fn file(&self) -> PathBuf {
        match &self.loaded {
            Ok(loaded) => loaded.resolved.file.clone(),
            Err(_) => pengvin_core::paths::config_file(),
        }
    }

    pub fn own(&self) -> Source {
        self.profile.clone().map_or(Source::File, Source::Profile)
    }

    pub fn profiles(&self) -> Vec<String> {
        let mut names = match &self.loaded {
            Ok(loaded) => loaded.resolved.profiles.clone(),
            Err(_) => self.profile.clone().into_iter().collect(),
        };
        names.sort();
        names
    }

    pub fn entry(&self, key: &str) -> Option<&Entry> {
        self.loaded.as_ref().ok()?.entries.iter().find(|entry| entry.key == key)
    }

    pub fn groups(&self, diagnostics: bool) -> Vec<&'static str> {
        let mut groups = Vec::new();
        for entry in self.loaded.iter().flat_map(|loaded| &loaded.entries) {
            if (diagnostics || !entry.diagnostic) && !groups.contains(&entry.group) {
                groups.push(entry.group);
            }
        }
        groups
    }
}

pub fn s(text: impl AsRef<str>) -> SharedString {
    SharedString::from(text.as_ref())
}

pub fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

pub fn strings(items: impl IntoIterator<Item = impl AsRef<str>>) -> ModelRc<SharedString> {
    model(items.into_iter().map(s).collect())
}

pub fn short(path: &Path) -> String {
    match path.strip_prefix(pengvin_core::paths::home()) {
        Ok(rest) if !rest.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

fn plain(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn label(entry: &Entry) -> String {
    let Some(value) = &entry.value else {
        return "Unset".to_owned();
    };
    if let Shape::Choice { options, .. } = &entry.shape
        && let Some(option) = options.iter().find(|option| option.value == *value)
    {
        return option.label.to_owned();
    }
    plain(value)
}

fn bytes(count: u64) -> String {
    match count {
        0 => "empty".to_owned(),
        1..1024 => format!("{count} B"),
        1024..1_048_576 => format!("{} KB", count / 1024),
        _ => format!("{:.1} MB", count as f64 / 1_048_576.0),
    }
}

fn ago(when: SystemTime) -> String {
    let seconds = when.elapsed().map(|passed| passed.as_secs()).unwrap_or(0);
    match seconds {
        0..=89 => "just now".to_owned(),
        90..=5399 => format!("{} minutes ago", (seconds + 30) / 60),
        5400..=129_599 => format!("{} hours ago", (seconds + 1800) / 3600),
        _ => format!("{} days ago", (seconds + 43_200) / 86_400),
    }
}

pub fn profiles(snapshot: &Snapshot) -> Vec<ProfileItem> {
    let file = short(&snapshot.file());
    let colour = |index: usize| {
        let rgb = PROFILE_COLOURS[index % PROFILE_COLOURS.len()];
        Color::from_rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
    };
    let default = ProfileItem {
        name: s("default"),
        place: s(&file),
        colour: colour(0),
        active: snapshot.profile.is_none(),
    };
    let named = snapshot.profiles().into_iter().enumerate().map(|(index, name)| ProfileItem {
        place: s(format!("[profile.{name}] in {file}")),
        colour: colour(index + 1),
        active: snapshot.profile.as_deref() == Some(&name),
        name: s(name),
    });
    std::iter::once(default).chain(named).collect()
}

pub fn checks(snapshot: &Snapshot) -> Vec<CheckItem> {
    let check = |title: &str, detail: String, mark: Mark, action: CheckAction| CheckItem {
        title: s(title),
        detail: s(detail),
        mark,
        action,
    };
    let loaded = match &snapshot.loaded {
        Ok(loaded) => loaded,
        Err(failure) => {
            return vec![check("The config was refused", failure.message().to_owned(), Mark::Problem, CheckAction::None)];
        }
    };
    let problems: &[Failure] = loaded.plan.as_ref().err().map_or(&[], Vec::as_slice);
    let mut checks: Vec<CheckItem> = problems
        .iter()
        .map(|problem| {
            let (title, action) = match problem {
                Failure::Game(_) => ("Game", CheckAction::ChooseGame),
                Failure::Driver(_) => ("Driver", CheckAction::None),
                _ => ("This program", CheckAction::None),
            };
            check(title, problem.message().to_owned(), Mark::Problem, action)
        })
        .collect();
    for note in loaded.plan.iter().flat_map(|plan| &plan.notes) {
        checks.push(check("Note", note.clone(), Mark::Note, CheckAction::None));
    }
    if !problems.iter().any(|problem| matches!(problem, Failure::Game(_)))
        && let Some(game) = &loaded.resolved.settings.game
    {
        checks.push(check("Game", short(game), Mark::Ok, CheckAction::None));
    }
    if !problems.iter().any(|problem| matches!(problem, Failure::Driver(_))) {
        let detail = format!("{}: {}", pengvin_core::config::name(&loaded.driver.family), loaded.driver.reason);
        checks.push(check("Driver", detail, Mark::Ok, CheckAction::None));
    }
    checks
}

pub fn headline(snapshot: &Snapshot) -> &'static str {
    let Ok(loaded) = &snapshot.loaded else {
        return "Something failed";
    };
    match &loaded.plan {
        Ok(_) => "Ready to play",
        Err(problems) if problems.iter().any(|problem| matches!(problem, Failure::Game(_))) => "Where is the game?",
        Err(problems) if problems.iter().any(|problem| matches!(problem, Failure::Driver(_))) => "No driver yet",
        Err(_) => "Not ready",
    }
}

pub fn subline(snapshot: &Snapshot) -> String {
    let Ok(loaded) = &snapshot.loaded else {
        return String::new();
    };
    let shown = |key: &str| snapshot.entry(key).map(label);
    let output = match snapshot.entry("display.output") {
        Some(Entry { value: None, .. }) | None => "the monitor's size".to_owned(),
        Some(entry) => label(entry),
    };
    let parts = [
        shown("title.console").unwrap_or_default(),
        output,
        format!("saves in {}", short(&loaded.resolved.settings.paths.saves)),
    ];
    parts.join(" · ")
}

pub fn last(last: &Last) -> (String, String, bool) {
    let title = match last.outcome {
        Outcome::Exited => "Last run ended normally".to_owned(),
        Outcome::DeviceLost => "Last run lost the GPU".to_owned(),
        Outcome::Killed => "Last run was stopped".to_owned(),
        Outcome::Interrupted => "Last run was interrupted".to_owned(),
        Outcome::Failed => format!("Last run failed (exit {})", last.exit_code),
    };
    let mut detail = vec![last.started.replace('T', " ")];
    if let Some(profile) = &last.profile {
        detail.push(format!("profile {profile}"));
    }
    if let Some(name) = last.log.file_name() {
        detail.push(name.to_string_lossy().into_owned());
    }
    (title, detail.join(" · "), last.outcome != Outcome::Exited)
}

pub fn places(snapshot: &Snapshot) -> Vec<Place> {
    let place = |label: &str, path: &Path, opens: bool| Place {
        label: s(label),
        shown: s(short(path)),
        path: s(if opens { path.to_string_lossy() } else { "".into() }),
    };
    let mut places = Vec::new();
    if let Ok(loaded) = &snapshot.loaded {
        let settings = &loaded.resolved.settings;
        if let Some(game) = &settings.game {
            places.push(place("Game", game, true));
        }
        places.push(place("Saves", &settings.paths.saves, true));
        places.push(place("Logs", &settings.paths.logs, true));
        places.push(place("Shaders", &settings.paths.cache, true));
    }
    places.push(place("Settings", &snapshot.file(), false));
    places
}

pub fn overrides(snapshot: &Snapshot) -> Vec<Override> {
    let own = snapshot.own();
    snapshot
        .loaded
        .iter()
        .flat_map(|loaded| &loaded.entries)
        .filter(|entry| entry.source == own)
        .map(|entry| Override {
            key: s(&entry.key),
            value: s(entry.value.as_ref().map(plain).unwrap_or_default()),
        })
        .collect()
}

pub fn setting(entry: &Entry, own: &Source) -> SettingItem {
    let text = entry.value.as_ref().map(plain).unwrap_or_default();
    let (kind, choices, chosen, open) = match &entry.shape {
        Shape::Switch => (SettingKind::Toggle, Vec::new(), -1, false),
        Shape::Text => (SettingKind::Text, Vec::new(), -1, false),
        Shape::Path => (SettingKind::Path, Vec::new(), -1, false),
        Shape::Choice { options, open } => {
            let chosen = options.iter().position(|option| Some(&option.value) == entry.value.as_ref());
            let labels = options.iter().map(|option| option.label).collect();
            (SettingKind::Choice, labels, chosen.map_or(-1, |index| index as i32), *open)
        }
    };
    let origin = match &entry.source {
        Source::Menu => "set in the in-game menu, which wins over config.toml".to_owned(),
        Source::Default => "default".to_owned(),
        other => format!("from {other}"),
    };
    SettingItem {
        key: s(&entry.key),
        title: s(&entry.title),
        help: s(entry.help),
        kind,
        on: entry.value == Some(toml::Value::Boolean(true)),
        text: s(text),
        placeholder: s("Unset"),
        choices: strings(choices),
        chosen,
        shown: s(label(entry)),
        open,
        here: entry.source == *own,
        origin: s(origin),
    }
}

pub fn settings_place(snapshot: &Snapshot) -> String {
    let file = short(&snapshot.file());
    match &snapshot.profile {
        Some(profile) => format!("{file} [profile.{profile}]"),
        None => file,
    }
}

pub fn component(step: Step) -> Component {
    match step {
        Step::Mesa => Component::Mesa,
        Step::Fsr4 => Component::Fsr4,
    }
}

pub fn step(status: &Status) -> StepItem {
    let place = short(&status.place);
    let (title, command) = match status.step {
        Step::Mesa => ("Patched RADV", "pengvin setup mesa"),
        Step::Fsr4 => ("FSR 4", "pengvin setup fsr4"),
    };
    let (state, meta) = match (status.step, &status.state) {
        (_, Kept::Current) => (StepState::Done, format!("installed in {place}")),
        (_, Kept::Stale) => (StepState::Needed, "not the driver this pengvin builds: set it up again".to_owned()),
        (Step::Mesa, Kept::Missing) => (StepState::Needed, "this profile's driver, and it is not built yet".to_owned()),
        (Step::Mesa, Kept::Unused) => (StepState::Skipped, "this profile runs on the system's driver".to_owned()),
        (Step::Fsr4, Kept::Missing) => (StepState::Needed, "on in this profile, and AMD's files are not fetched yet".to_owned()),
        (Step::Fsr4, Kept::Unused) => (StepState::Optional, "off in this profile".to_owned()),
    };
    StepItem {
        component: component(status.step),
        title: s(title),
        command: s(command),
        state,
        meta: s(meta),
        progress: 0.0,
    }
}

pub fn installed(snapshot: &Snapshot) -> String {
    match &snapshot.installed {
        Some(installed) => format!("Commit {}, in {}", installed.commit, short(&install::current())),
        None => "Nothing is installed yet.".to_owned(),
    }
}

pub fn unmanaged() -> String {
    format!(
        "Updates are built from the source in {}, which install.sh sets up. A build made elsewhere updates where it was made.",
        short(&install::source())
    )
}

pub fn running() -> String {
    let exe = std::env::current_exe().map(|exe| short(&exe)).unwrap_or_default();
    format!("This window runs {exe}: commit {} of {}.", revision::SHORT, revision::DATE)
}

pub fn log_item(file: &logs::File) -> LogItem {
    LogItem {
        name: s(file.path.file_name().unwrap_or_default().to_string_lossy()),
        path: s(file.path.to_string_lossy()),
        when: s(format!("{} · {}", ago(file.modified), bytes(file.size))),
        live: false,
    }
}

pub fn live_item() -> LogItem {
    LogItem {
        name: s("Live output"),
        path: s(""),
        when: s("running"),
        live: true,
    }
}
