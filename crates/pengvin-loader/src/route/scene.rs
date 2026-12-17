//! A scene: a short file of steps run once the world is up (go to a place, set the clock and the weather,
//! wait, take a named shot), after which the route ends. A visual bug becomes a file anyone reruns to see the
//! same view before and after a fix. The grammar is at the top of `config/scenes/downtown.txt`.
//!
//! A shot is asked here on the script tick and taken by the presenter on the next frame it shows
//! (`pengvin-gpu`'s `shot`), which writes the file and then says so; the scene waits for that before its next
//! step, so a step after a shot never runs before the picture exists.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::tour::{self, AFTER_TICKS, Machine, READY_TICKS, Stop, World};
use super::{End, stamp};

/// A shot not written in this long loses the run: the presenter stopped presenting, or the read never came back.
const SHOT_MOST_MS: u128 = 30_000;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    Go(Stop),
    Clock(u32, u32),
    Weather(String),
    Wait(u128),
    Shot(String),
}

fn word_name(word: &str) -> bool {
    !word.is_empty() && !word.starts_with('.') && word.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn step(words: &[&str]) -> Result<Step, String> {
    let (&verb, rest) = words.split_first().ok_or("no step")?;
    let one = |what: &str| match rest {
        [word] => Ok(*word),
        _ => Err(format!("`{verb}` takes {what}, got {} words", rest.len())),
    };
    match verb {
        "go" => {
            if !(4..=5).contains(&rest.len()) {
                return Err(format!("`go` takes NAME X Y Z [HEADING|-], got {} words", rest.len()));
            }
            Ok(Step::Go(Stop {
                name: rest[0].into(),
                x: tour::number(rest[1], "x")?,
                y: tour::number(rest[2], "y")?,
                z: tour::height(rest[3])?,
                heading: rest.get(4).map(|h| tour::heading(h)).transpose()?.flatten(),
                dwell: Some(0),
            }))
        }
        "clock" => {
            let text = one("H:MM")?;
            let (h, m) = text.split_once(':').unwrap_or((text, "0"));
            match (h.parse::<u32>(), m.parse::<u32>()) {
                (Ok(h), Ok(m)) if h < 24 && m < 60 => Ok(Step::Clock(h, m)),
                _ => Err(format!("clock `{text}` is not H:MM from 0:00 to 23:59")),
            }
        }
        "weather" => {
            let name = one("a weather's name")?;
            if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err(format!("weather `{name}` is not a name"));
            }
            Ok(Step::Weather(name.to_ascii_lowercase()))
        }
        "wait" => {
            let seconds = tour::number(one("SECONDS")?, "seconds")?;
            if !(0.0..=3600.0).contains(&seconds) {
                return Err(format!("wait {seconds}: want 0 to 3600 seconds"));
            }
            Ok(Step::Wait((f64::from(seconds) * 1000.0).round() as u128))
        }
        "shot" => {
            let name = one("NAME")?;
            if !word_name(name) {
                return Err(format!("shot `{name}`: a name is letters, digits, `_`, `-` and `.`, not first"));
            }
            Ok(Step::Shot(name.into()))
        }
        _ => Err(format!("`{verb}` is not a step: go, clock, weather, wait or shot")),
    }
}

pub(crate) fn parse(text: &str) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    let mut names = std::collections::HashSet::new();
    for (n, line) in text.lines().enumerate() {
        let words: Vec<&str> = line.split('#').next().unwrap_or_default().split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let at = |e: String| format!("line {}: {e}", n + 1);
        let step = step(&words).map_err(at)?;
        if let Step::Shot(name) = &step
            && !names.insert(name.clone())
        {
            return Err(at(format!("a second shot named `{name}`")));
        }
        steps.push(step);
    }
    if steps.is_empty() {
        return Err("no steps".into());
    }
    Ok(steps)
}

#[derive(Debug, Default)]
enum Asked {
    #[default]
    Idle,
    Wanted(PathBuf),
    Taking,
    Taken(Result<PathBuf, String>),
}

/// The hand-over of a shot between the script tick, which asks, and the presenter, which takes it.
#[derive(Debug, Default)]
pub struct Shots(Mutex<Asked>);

impl Shots {
    pub const fn new() -> Self {
        Self(Mutex::new(Asked::Idle))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Asked> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ask(&self, path: PathBuf) {
        *self.lock() = Asked::Wanted(path);
    }

    /// For the presenter: the file the frame it shows now goes to, once for each shot asked.
    pub fn wanted(&self) -> Option<PathBuf> {
        let mut asked = self.lock();
        match std::mem::take(&mut *asked) {
            Asked::Wanted(path) => {
                *asked = Asked::Taking;
                Some(path)
            }
            other => {
                *asked = other;
                None
            }
        }
    }

    /// For the presenter: the shot it took is written to `path`, or why not.
    pub fn taken(&self, result: Result<PathBuf, String>) {
        let mut asked = self.lock();
        if matches!(*asked, Asked::Taking) {
            *asked = Asked::Taken(result);
        }
    }

    fn result(&self) -> Option<Result<PathBuf, String>> {
        let mut asked = self.lock();
        match std::mem::take(&mut *asked) {
            Asked::Taken(result) => Some(result),
            other => {
                *asked = other;
                None
            }
        }
    }
}

/// The run's shots, asked by the scene and taken by the presenter.
pub static SHOTS: Shots = Shots::new();

enum Doing {
    /// The player ped is up; the world gets `AFTER_TICKS` more, as for a tour.
    World(u32),
    Next,
    Go(Box<Machine>),
    Wait { until_ms: u128 },
    Shot { name: String, since_ms: u128 },
    Done,
}

pub(crate) struct Scene {
    steps: Vec<Step>,
    next: usize,
    doing: Doing,
    ready: u32,
    shots: PathBuf,
    asks: &'static Shots,
    ms: fn() -> u128,
    over: fn() -> bool,
}

impl Scene {
    pub(crate) fn new(steps: Vec<Step>, shots: &Path, asks: &'static Shots, ms: fn() -> u128, over: fn() -> bool) -> Self {
        Scene { steps, next: 0, doing: Doing::World(0), ready: 0, shots: shots.to_path_buf(), asks, ms, over }
    }

    /// One script tick. Gives how the scene ended, once, on the tick it ends.
    pub(crate) fn tick(&mut self, frame: u32, ped_exists: bool, world: &dyn World) -> Option<End> {
        if matches!(self.doing, Doing::Done) {
            return None;
        }
        if !ped_exists {
            if self.ready >= READY_TICKS {
                tracing::info!("script scene: the player ped is gone, {}; waiting for it again", stamp(frame));
            }
            self.ready = 0;
            return None;
        }
        self.ready = self.ready.saturating_add(1);
        if self.ready < READY_TICKS {
            return None;
        }
        let end = self.step(frame, world);
        if end.is_some() {
            self.doing = Doing::Done;
        }
        end
    }

    fn step(&mut self, frame: u32, world: &dyn World) -> Option<End> {
        loop {
            match &mut self.doing {
                Doing::World(ticks) => {
                    *ticks += 1;
                    if *ticks < AFTER_TICKS {
                        return None;
                    }
                    world.max_wanted_level(0);
                    tracing::info!("script scene: the world is up, {} step(s), {}", self.steps.len(), stamp(frame));
                    self.doing = Doing::Next;
                }
                Doing::Next => {
                    let Some(step) = self.steps.get(self.next).cloned() else {
                        tracing::info!("script scene: done, {}", stamp(frame));
                        return Some(End::Done);
                    };
                    self.next += 1;
                    let now = (self.ms)();
                    match step {
                        Step::Go(stop) => self.doing = Doing::Go(Box::new(Machine::go(stop, self.ms))),
                        Step::Clock(h, m) => {
                            world.set_clock(h, m);
                            let (nh, nm) = world.clock();
                            tracing::info!("script scene: clock set to {h:02}:{m:02}, reads {nh:02}:{nm:02}, {}", stamp(frame));
                        }
                        Step::Weather(name) => {
                            world.set_weather(super::downtown::joaat(name.as_bytes()));
                            tracing::info!("script scene: weather {name}, {}", stamp(frame));
                        }
                        Step::Wait(ms) => self.doing = Doing::Wait { until_ms: now + ms },
                        Step::Shot(name) => {
                            let path = self.shots.join(format!("{name}.png"));
                            tracing::info!("script scene: shot {name} asked for {}, {}", path.display(), stamp(frame));
                            self.asks.ask(path);
                            self.doing = Doing::Shot { name, since_ms: now };
                        }
                    }
                }
                Doing::Go(machine) => {
                    machine.tick(frame, true, world);
                    if !machine.finished() {
                        return None;
                    }
                    if (self.over)() {
                        // The go lost the route and said why.
                        self.doing = Doing::Done;
                        return None;
                    }
                    self.doing = Doing::Next;
                }
                Doing::Wait { until_ms } => {
                    if (self.ms)() < *until_ms {
                        return None;
                    }
                    self.doing = Doing::Next;
                }
                Doing::Shot { name, since_ms } => {
                    match self.asks.result() {
                        Some(Ok(path)) => {
                            tracing::info!("script scene: shot {name} written to {}, {}", path.display(), stamp(frame));
                            self.doing = Doing::Next;
                        }
                        Some(Err(why)) => return Some(End::Lost(format!("shot {name}: {why}"))),
                        None if (self.ms)().saturating_sub(*since_ms) >= SHOT_MOST_MS => {
                            return Some(End::Lost(format!("shot {name}: not written in {} s", SHOT_MOST_MS / 1000)));
                        }
                        None => return None,
                    }
                }
                Doing::Done => return None,
            }
        }
    }
}

static SCENE: Mutex<Option<Scene>> = Mutex::new(None);

fn read(text: &super::Text<super::Scenes>) -> Result<Vec<Step>, String> {
    if let super::Text::File(path) = text {
        use std::io::Read;
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let mut content = String::new();
        file.take(1_048_577).read_to_string(&mut content).map_err(|e| e.to_string())?;
        if content.len() > 1_048_576 {
            return Err("scene exceeds 1 MiB".into());
        }
        parse(&content)
    } else {
        parse(&text.read()?)
    }
}

pub fn validate(text: &super::Text<super::Scenes>) -> Result<(), String> {
    read(text).map(|_| ()).map_err(|why| format!("{text}: {why}"))
}

/// The scene the settings ask for, read and parsed; one that cannot be loses the route.
pub(crate) fn asked() -> Option<Scene> {
    let script = crate::settings::settings().script.as_ref()?;
    let super::Route::Scene(text) = &script.route else {
        return None;
    };
    match read(text) {
        Ok(steps) => Some(Scene::new(steps, &script.shots, &SHOTS, crate::script_hook::process_ms, super::over)),
        Err(why) => {
            tracing::error!("script scene: not run: {text}: {why}");
            super::lost(format_args!("{text}: {why}"));
            None
        }
    }
}

pub(crate) fn start(scene: Scene) {
    crate::script_hook::process_ms();
    if let Err(why) = std::fs::create_dir_all(&scene.shots) {
        tracing::warn!("script scene: the shots folder {}: {why}", scene.shots.display());
    }
    tracing::info!("script scene: {} step(s), shots to {}", scene.steps.len(), scene.shots.display());
    *SCENE.lock().unwrap_or_else(|e| e.into_inner()) = Some(scene);
}

pub(crate) fn tick(frame: u32, ped_exists: bool, world: &dyn World) {
    let Ok(mut scene) = SCENE.try_lock() else {
        return;
    };
    let end = scene.as_mut().and_then(|scene| scene.tick(frame, ped_exists, world));
    drop(scene);
    if let Some(end) = end {
        super::ended(end);
    }
}

#[cfg(test)]
mod tests;
