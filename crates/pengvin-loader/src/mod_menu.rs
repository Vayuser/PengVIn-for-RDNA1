use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use pengvin_probe::Mutex;
use std::time::{Duration, Instant};

use crate::route::downtown;
use crate::script_hook::{Cells, Native, Natives};
use pengvin_core::menu::{self, Destination, Request, Vehicle, VehicleCategory, WEATHERS};

use crate::route::tour::World;

const READY_TICKS: u32 = 60;
const POLL_TICKS: u32 = 15;
const STATUS_TICKS: u32 = 30;
const BENCHMARK_TICKS: u32 = 300;
const GOD_TICKS: u32 = 60;
const DEFAULT_MAX_WANTED: i32 = 5;
const BEGIN_TICKS: u32 = 120;
const TELEPORT_TICKS: u32 = 900;
const QUEUE_MAX: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Command {
    Teleport { at: [f32; 3], degrees: f32 },
    Clock { hours: u32, minutes: u32 },
    Weather(String),
    Wanted(i32),
    ClearWanted,
    NeverWanted(bool),
    NeverWantedToggle,
    God(bool),
    GodToggle,
    ClockStep(i32),
    WeatherStep(i32),
    Destination(Destination),
    Spawn(&'static Vehicle),
    AddCash,
    Save,
    RepairVehicle,
    Heal,
    RunBenchmark,
}

pub(crate) fn hash(name: &str) -> u32 {
    crate::route::downtown::joaat(name.as_bytes())
}

fn number(word: Option<&str>, what: &str) -> Result<f32, String> {
    let word = word.ok_or_else(|| format!("{what} is missing"))?;
    word.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("{what}: `{word}` is not a number"))
}

pub(crate) fn parse(line: &str) -> Result<Option<Command>, String> {
    let line = line.split('#').next().unwrap_or("").trim();
    let mut words = line.split_whitespace();
    let Some(verb) = words.next() else {
        return Ok(None);
    };
    let command = match verb.to_ascii_lowercase().as_str() {
        "teleport" => {
            let at = [
                number(words.next(), "x")?,
                number(words.next(), "y")?,
                number(words.next(), "z")?,
            ];
            let degrees = words
                .next()
                .map_or(Ok(0.0), |w| number(Some(w), "heading"))?;
            Command::Teleport { at, degrees }
        }
        "clock" => {
            let hours = number(words.next(), "hours")?;
            let minutes = number(words.next(), "minutes")?;
            if !(0.0..24.0).contains(&hours) || !(0.0..60.0).contains(&minutes) {
                return Err(format!(
                    "clock {hours} {minutes}: hours 0 to 23, minutes 0 to 59"
                ));
            }
            Command::Clock {
                hours: hours as u32,
                minutes: minutes as u32,
            }
        }
        "weather" => {
            let name = words.next().ok_or("weather: no name")?;
            if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err(format!("weather: `{name}` is not a name"));
            }
            Command::Weather(name.to_ascii_lowercase())
        }
        "wanted" => {
            let level = number(words.next(), "level")?;
            if !(0.0..=9.0).contains(&level) {
                return Err(format!("wanted {level}: 0 to 9"));
            }
            Command::Wanted(level as i32)
        }
        "god" => match words.next() {
            Some("on") => Command::God(true),
            Some("off") => Command::God(false),
            other => return Err(format!("god: `{}` is not on or off", other.unwrap_or(""))),
        },
        "spawn" => {
            let model = words.next().ok_or("spawn: missing vehicle model")?;
            let vehicle =
                menu::vehicle_by_model(model).ok_or_else(|| format!("unknown vehicle `{model}`"))?;
            Command::Spawn(vehicle)
        }
        "destination" => Command::Destination(match words.next() {
            Some("airport") => Destination::Airport,
            Some("beach") => Destination::Beach,
            Some("downtown") => Destination::Downtown,
            Some("golf_island") => Destination::GolfIsland,
            _ => return Err("unknown destination".into()),
        }),
        "clear_wanted" => Command::ClearWanted,
        "never_wanted" => match words.next() {
            None => Command::NeverWantedToggle,
            Some("on") => Command::NeverWanted(true),
            Some("off") => Command::NeverWanted(false),
            other => {
                return Err(format!(
                    "never_wanted: `{}` is not on or off",
                    other.unwrap_or("")
                ));
            }
        },
        "add_cash" => Command::AddCash,
        "save" => Command::Save,
        "repair" => Command::RepairVehicle,
        "heal" => Command::Heal,
        other => return Err(format!("`{other}` is not a command")),
    };
    Ok(Some(command))
}

struct Teleporting {
    to: [f32; 3],
    since: u32,
    begun: bool,
}

struct Menu {
    dir: PathBuf,
    ready: u32,
    ticks: u32,
    queue: VecDeque<Command>,
    teleport: Option<Teleporting>,
    god: bool,
    wanted_max: i32,
    never_wanted: bool,
    never_wanted_applied: bool,
    frame: Option<u32>,
    spawn: Option<Spawn>,
    saving: Option<(u64, Instant)>,
    benchmark: menu::Benchmark,
    benchmark_at: Option<u32>,
    status: String,
    full_said: bool,
}

static MENU: Mutex<Option<Menu>> = Mutex::new(None);

/// The wanted cap the menu restores after a flight hands control back.
///
/// `None` while the menu is not running, so the flight restores the title's own default.
pub(crate) fn wanted_cap() -> Option<i32> {
    let menu = MENU.lock().unwrap_or_else(|e| e.into_inner());
    menu.as_ref()
        .map(|menu| menu_wanted_cap(menu.never_wanted, menu.wanted_max))
}

/// Never Wanted forbids every star; otherwise the player's chosen cap stands.
fn menu_wanted_cap(never_wanted: bool, wanted_max: i32) -> i32 {
    if never_wanted { 0 } else { wanted_max }
}

pub(crate) fn requested() -> Option<PathBuf> {
    crate::settings::settings().mod_menu.clone().map(PathBuf::from)
}

pub(crate) fn start(dir: PathBuf) {
    if let Err(why) = std::fs::create_dir_all(&dir) {
        tracing::error!(dir = %dir.display(), %why, "mod menu: off: its folder could not be made");
        return;
    }
    for name in command_files(&dir) {
        let _ = std::fs::remove_file(dir.join(name));
    }
    pengvin_core::menu::start();
    tracing::info!(dir = %dir.display(), "mod menu: on; command files go there, F11 opens the in-game menu");
    *MENU.lock().unwrap_or_else(|e| e.into_inner()) = Some(Menu {
        dir,
        ready: 0,
        ticks: 0,
        queue: VecDeque::new(),
        teleport: None,
        god: false,
        wanted_max: DEFAULT_MAX_WANTED,
        never_wanted: false,
        never_wanted_applied: false,
        frame: None,
        spawn: None,
        saving: None,
        benchmark: menu::Benchmark::default(),
        benchmark_at: None,
        status: String::new(),
        full_said: false,
    });
}

fn command_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("cmd-") && n.ends_with(".txt"))
        .collect();
    names.sort();
    names
}

pub(crate) fn tick(frame: u32, ped_exists: bool, natives: &Natives<'_>) -> bool {
    let Ok(mut menu) = MENU.try_lock() else {
        return false;
    };
    let Some(menu) = menu.as_mut() else {
        return false;
    };
    if menu.frame != Some(frame) {
        menu.frame = Some(frame);
        menu.tick(ped_exists, natives, Some(natives));
    }
    ped_exists && menu.poll_spawn(natives)
}

impl Menu {
    fn tick(&mut self, ped_exists: bool, world: &dyn World, natives: Option<&Natives<'_>>) {
        // No flight owns the screen, so the menu may open again, unless a requested run is still preparing.
        menu::resume_unless(crate::route::flight::preparing);
        if !ped_exists {
            self.ready = 0;
            self.teleport = None;
            self.spawn = None;
            self.never_wanted_applied = false;
            menu::publish(
                self.god,
                self.never_wanted,
                None,
                None,
                "",
                menu::Benchmark::Unavailable("the benchmark needs gameplay".into()),
            );
            return;
        }
        self.ready += 1;
        self.ticks = self.ticks.wrapping_add(1);
        if self.ready < READY_TICKS {
            return;
        }
        if self.never_wanted && !self.never_wanted_applied {
            world.max_wanted_level(0);
            self.never_wanted_applied = true;
        }
        self.poll_save();
        self.take_requests();
        if self.ticks.is_multiple_of(POLL_TICKS) {
            self.take_files();
        }
        match self.teleport.take() {
            Some(t) => self.teleport = self.follow(t, world),
            None => {
                if self.spawn.is_none()
                    && let Some(command) = self.queue.pop_front()
                {
                    self.run(command, world, natives);
                }
            }
        }
        if self.god && self.ticks.is_multiple_of(GOD_TICKS) {
            world.invincible(world.player(), true);
        }
        if self.never_wanted {
            self.keep_wanted_clear(world);
        }
        self.publish(world, natives);
        if self.ticks.is_multiple_of(STATUS_TICKS) {
            self.write_status(world);
        }
    }

    fn take_files(&mut self) {
        for name in command_files(&self.dir) {
            let path = self.dir.join(&name);
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let _ = std::fs::remove_file(&path);
            for line in text.lines() {
                match parse(line) {
                    Ok(None) => {}
                    Ok(Some(command)) => self.enqueue(command),
                    Err(why) => tracing::warn!(file = %name, %why, "mod menu: a line was not run"),
                }
            }
        }
    }

    fn enqueue(&mut self, command: Command) {
        if self.queue.len() >= QUEUE_MAX {
            if !std::mem::replace(&mut self.full_said, true) {
                tracing::warn!("mod menu: {QUEUE_MAX} commands wait; the rest are dropped");
            }
        } else {
            self.queue.push_back(command);
        }
    }

    fn take_requests(&mut self) {
        for request in menu::take_requests() {
            let command = match request {
                Request::GodToggle => Command::GodToggle,
                Request::ClearWanted => Command::ClearWanted,
                Request::NeverWantedToggle => Command::NeverWantedToggle,
                Request::ClockStep(delta) => Command::ClockStep(delta),
                Request::WeatherStep(delta) => Command::WeatherStep(delta),
                Request::Teleport(destination) => Command::Destination(destination),
                Request::Spawn(vehicle) => Command::Spawn(vehicle),
                Request::AddCash => Command::AddCash,
                Request::Save => Command::Save,
                Request::RepairVehicle => Command::RepairVehicle,
                Request::Heal => Command::Heal,
                Request::RunBenchmark => Command::RunBenchmark,
            };
            // A second Enter before the queued run starts must not launch it twice.
            if command == Command::RunBenchmark && self.queue.contains(&Command::RunBenchmark) {
                continue;
            }
            self.enqueue(command);
        }
    }

    fn publish(&mut self, world: &dyn World, natives: Option<&Natives<'_>>) {
        self.refresh_benchmark();
        let (hours, minutes) = world.clock();
        menu::publish(
            self.god,
            self.never_wanted,
            Some((hours.rem_euclid(24) as u32, minutes.rem_euclid(60) as u32)),
            natives.and_then(current_weather),
            &self.status,
            self.benchmark.clone(),
        );
    }

    fn refresh_benchmark(&mut self) {
        if self
            .benchmark_at
            .is_some_and(|at| self.ticks.wrapping_sub(at) < BENCHMARK_TICKS)
        {
            return;
        }
        self.benchmark = match crate::route::flight::benchmark_availability() {
            crate::route::flight::BenchmarkAvailability::Available => menu::Benchmark::Available,
            crate::route::flight::BenchmarkAvailability::Unavailable(why) => {
                menu::Benchmark::Unavailable(why)
            }
        };
        self.benchmark_at = Some(self.ticks);
    }

    fn run(&mut self, command: Command, world: &dyn World, natives: Option<&Natives<'_>>) {
        tracing::info!(?command, "mod menu: running");
        match command {
            Command::Teleport { at, degrees } => self.teleport(world, at, degrees),
            Command::Destination(destination) => {
                self.teleport(world, destination_coords(destination), 0.0)
            }
            Command::Clock { hours, minutes } => world.set_clock(hours, minutes),
            Command::ClockStep(delta) => {
                let (h, m) = world.clock();
                let next = (h + i64::from(delta)).rem_euclid(24) as u32;
                world.set_clock(next, m.rem_euclid(60) as u32);
                tracing::info!(from = h, to = next, minute = m, "mod menu: clock adjusted");
            }
            Command::Weather(name) => world.set_weather(hash(&name)),
            Command::WeatherStep(delta) => {
                let next = natives.and_then(current_weather).map_or_else(
                    || if delta > 0 { 0 } else { WEATHERS.len() - 1 },
                    |index| menu::cycle(index, delta, WEATHERS.len()),
                );
                let (label, name) = WEATHERS[next];
                world.set_weather(hash(name));
                if natives.and_then(current_weather) == Some(next) {
                    self.feedback(format!("Weather set to {label}"));
                } else {
                    self.feedback("Weather change unconfirmed");
                }
            }
            Command::Wanted(level) => {
                self.wanted_max = level;
                world.max_wanted_level(level);
            }
            Command::ClearWanted => self.clear_wanted(world),
            Command::NeverWanted(on) => self.set_never_wanted(on, world),
            Command::NeverWantedToggle => self.set_never_wanted(!self.never_wanted, world),
            Command::God(on) => {
                self.god = on;
                world.invincible(world.player(), on);
            }
            Command::GodToggle => {
                self.god = !self.god;
                world.invincible(world.player(), self.god);
            }
            Command::Spawn(vehicle) => {
                self.spawn = Some(Spawn::Looking {
                    vehicle,
                    since: Instant::now(),
                    checked: HashSet::new(),
                    probes: 0,
                    last_error: None,
                });
                self.feedback(format!("Spawning {}...", vehicle.name));
            }
            Command::AddCash => {
                let result = natives
                    .ok_or("Wallet unavailable")
                    .and_then(|n| crate::mod_menu_wallet::add(n.title_base(), menu::CASH_STEP));
                match result {
                    Ok((_, after)) => {
                        self.feedback(format!("Wallet ${after} (HUD updates after next buy)"))
                    }
                    Err(why) => self.feedback(why),
                }
            }
            Command::RepairVehicle => {
                if let Some(n) = natives {
                    self.repair_vehicle(n);
                }
            }
            Command::Heal => {
                if let Some(n) = natives {
                    self.heal(n);
                }
            }
            Command::Save => {
                if let Some(n) = natives {
                    self.request_save(n);
                }
            }
            Command::RunBenchmark => match crate::route::flight::request_benchmark() {
                Ok(()) => {
                    menu::suspend();
                    self.feedback("Benchmark starting...");
                }
                Err(why) => self.feedback(why),
            },
        }
    }

    fn repair_vehicle(&mut self, n: &Natives<'_>) {
        let [ped, ped_ref] = n.player();
        if ped == 0 {
            self.feedback("Player unavailable");
            return;
        }
        let car = call(n, Native::GetVehiclePedIsUsing, &[ped, ped_ref, 0], 2);
        let [car, car_ref] = [car[0], car[1]];
        if car == 0 {
            self.feedback("Get in a vehicle first");
            return;
        }

        let getters = [
            Native::GetVehicleEngineHealth,
            Native::GetVehicleBodyHealth,
            Native::GetVehiclePetrolTankHealth,
        ];
        let read_condition =
            || getters.map(|native| f32::from_bits(call(n, native, &[car, car_ref], 1)[0] as u32));
        let read_headlights = || {
            [
                Native::GetLeftHeadlightDamaged,
                Native::GetRightHeadlightDamaged,
            ]
            .map(|native| call(n, native, &[car, car_ref], 1)[0] != 0)
        };

        let condition_before = read_condition();
        let headlights_before = read_headlights();
        call(n, Native::SetVehicleFixed, &[car, car_ref], 0);
        const FULL_CONDITION: f32 = 1_000.0;
        for native in [
            Native::SetVehicleEngineHealth,
            Native::SetVehicleBodyHealth,
            Native::SetVehiclePetrolTankHealth,
        ] {
            call(
                n,
                native,
                &[car, car_ref, u64::from(FULL_CONDITION.to_bits())],
                0,
            );
        }
        let condition_after = read_condition();
        let headlights_after = read_headlights();
        tracing::info!(
            ?condition_before,
            ?condition_after,
            ?headlights_before,
            ?headlights_after,
            "mod menu: vehicle repair readback"
        );
        let complete = condition_after
            .iter()
            .all(|&health| health >= FULL_CONDITION)
            && headlights_after == [false, false];
        self.feedback(if complete {
            "Vehicle repaired"
        } else {
            "Vehicle repair incomplete"
        });
    }

    fn heal(&mut self, n: &Natives<'_>) {
        let [ped, ped_ref] = n.player();
        if ped == 0 {
            self.feedback("Player unavailable");
            return;
        }
        let before = call(n, Native::GetEntityHealth, &[ped, ped_ref], 1)[0] as i32;
        let maximum = call(n, Native::GetEntityMaxHealth, &[ped, ped_ref, 0], 1)[0] as i32;
        if before <= 0 || maximum <= 0 {
            self.feedback("Health unavailable");
            return;
        }
        if before < maximum {
            call(
                n,
                Native::SetEntityHealth,
                &[ped, ped_ref, maximum as u64, 0, 0, 0, 0],
                0,
            );
        }
        let after = call(n, Native::GetEntityHealth, &[ped, ped_ref], 1)[0] as i32;
        tracing::info!(before, after, maximum, "mod menu: player health readback");
        self.feedback(if after >= maximum {
            "Health full"
        } else {
            "Heal unconfirmed"
        });
    }

    fn clear_wanted(&mut self, world: &dyn World) {
        if world.player() == [0, 0] {
            self.feedback("Player unavailable");
            return;
        }
        let before = world.wanted_level();
        world.clear_wanted_level();
        let after = world.wanted_level();
        tracing::info!(before, after, "mod menu: wanted level readback");
        self.feedback(match (before, after) {
            (0, 0) => "No active wanted level",
            (_, 0) => "Wanted level cleared",
            _ => "Wanted clear unconfirmed",
        });
    }

    fn set_never_wanted(&mut self, on: bool, world: &dyn World) {
        self.never_wanted = on;
        self.never_wanted_applied = on;
        world.max_wanted_level(menu_wanted_cap(on, self.wanted_max));
        if on {
            self.keep_wanted_clear(world);
        }
        self.feedback(if on {
            "Never wanted on"
        } else {
            "Never wanted off"
        });
    }

    fn keep_wanted_clear(&self, world: &dyn World) {
        if world.wanted_level() != 0 {
            world.clear_wanted_level();
        }
    }

    fn request_save(&mut self, n: &Natives<'_>) {
        if self.saving.is_some() {
            self.feedback("Save already requested");
            return;
        }
        let enabled = n.call(Native::AutosaveEnabled, &mut Cells([0; 16]), 0, 1).0[0] != 0;
        tracing::info!(enabled, "mod menu: title autosave setting");
        let before = menu::story_saves();
        let accepted = n
            .call(Native::RequestScriptSave, &mut Cells([0; 16]), 0, 1)
            .0[0]
            != 0;
        if accepted {
            self.saving = Some((before, Instant::now()));
            self.feedback("Save requested...");
        } else {
            self.feedback("Save unavailable right now");
        }
    }

    fn poll_save(&mut self) {
        let Some((before, since)) = self.saving else {
            return;
        };
        if menu::story_saves() != before {
            self.saving = None;
            self.feedback("Story save written");
        } else if since.elapsed() >= Duration::from_secs(30) {
            self.saving = None;
            self.feedback("Save write unconfirmed");
        }
    }

    fn feedback(&mut self, status: impl Into<String>) {
        self.status = status.into();
        tracing::info!(status = %self.status, "mod menu: result");
    }

    fn teleport(&mut self, world: &dyn World, at: [f32; 3], degrees: f32) {
        world.start_teleport(at, degrees.to_radians());
        self.teleport = Some(Teleporting {
            to: at,
            since: 0,
            begun: false,
        });
        self.feedback("Teleporting...");
    }

    fn poll_spawn(&mut self, n: &Natives<'_>) -> bool {
        let Some(spawn) = self.spawn.take() else {
            return false;
        };
        match spawn {
            Spawn::Looking {
                vehicle,
                since,
                mut checked,
                mut probes,
                mut last_error,
            } => {
                if since.elapsed() >= Duration::from_secs(30) {
                    tracing::warn!(
                        ?vehicle,
                        probes,
                        ?last_error,
                        "mod menu: vehicle script search timed out"
                    );
                    self.feedback("No active vehicle script");
                    return false;
                }
                let candidate = match downtown::current_program(n) {
                    Ok(program) if checked.insert(program) => {
                        probes += 1;
                        match downtown::vehicle_task_token(program) {
                            Ok(token) => Some((program, token)),
                            Err(why) => {
                                last_error = Some(why);
                                None
                            }
                        }
                    }
                    Ok(_) => None,
                    Err(why) => {
                        last_error = Some(why);
                        None
                    }
                };
                if let Some((program, token)) = candidate {
                    tracing::info!(
                        ?vehicle,
                        program = format_args!("{program:#x}"),
                        token,
                        "mod menu: creating vehicle"
                    );
                    match spawn_position(n, vehicle).and_then(|(at, heading)| {
                        downtown::spawn_vehicle(n, vehicle.key, at, heading, token)
                            .map_err(|why| why.to_string())
                    }) {
                        Ok(task) => {
                            self.spawn = Some(Spawn::Creating {
                                task,
                                thread: n.script_thread(),
                                since,
                            })
                        }
                        Err(why) => self.feedback(why),
                    }
                } else {
                    self.spawn = Some(Spawn::Looking {
                        vehicle,
                        since,
                        checked,
                        probes,
                        last_error,
                    });
                }
            }
            Spawn::Creating {
                mut task,
                thread,
                since,
            } => {
                if n.script_thread() == thread {
                    match task.poll(n) {
                        Ok(Some(_)) => self.feedback("Vehicle spawned"),
                        Err(why) => self.feedback(why.to_string()),
                        Ok(None) => {
                            self.spawn = Some(Spawn::Creating {
                                task,
                                thread,
                                since,
                            })
                        }
                    }
                } else if since.elapsed() < Duration::from_secs(60) {
                    self.spawn = Some(Spawn::Creating {
                        task,
                        thread,
                        since,
                    });
                } else {
                    self.feedback("Vehicle script ended before confirmation");
                }
            }
        }
        self.spawn.is_some()
    }

    fn follow(&mut self, mut t: Teleporting, world: &dyn World) -> Option<Teleporting> {
        t.since += 1;
        if world.teleport_active() {
            t.begun = true;
        } else if t.begun {
            let at = world.coords(world.player());
            tracing::info!(to = ?t.to, at = ?at, ticks = t.since, "mod menu: the teleport ended");
            if (at[0] - t.to[0]).hypot(at[1] - t.to[1]) <= 15.0 {
                self.feedback("Teleported");
            } else {
                self.feedback("Teleport destination unconfirmed");
            }
            return None;
        } else if t.since >= BEGIN_TICKS {
            tracing::warn!(to = ?t.to, "mod menu: the teleport never began");
            self.feedback("Teleport did not start");
            return None;
        }
        if t.since >= TELEPORT_TICKS {
            world.stop_teleport();
            tracing::warn!(to = ?t.to, ticks = t.since, "mod menu: the teleport did not end; stopped");
            self.feedback("Teleport timed out");
            return None;
        }
        Some(t)
    }

    fn write_status(&self, world: &dyn World) {
        let at = world.coords(world.player());
        let (hours, minutes) = world.clock();
        let text = format!(
            "{:.2} {:.2} {:.2} {hours} {minutes} {} {} {}\n",
            at[0],
            at[1],
            at[2] - 1.03,
            u8::from(self.teleport.is_some()),
            u8::from(self.god),
            u8::from(self.never_wanted)
        );
        let tmp = self.dir.join(".status.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, self.dir.join("status.txt"));
        }
    }
}

enum Spawn {
    Looking {
        vehicle: &'static Vehicle,
        since: Instant,
        checked: HashSet<u64>,
        probes: usize,
        last_error: Option<downtown::RouteError>,
    },
    Creating {
        task: downtown::Spawning,
        thread: usize,
        since: Instant,
    },
}

fn call(n: &Natives<'_>, native: Native, args: &[u64], returns: usize) -> [u64; 16] {
    let mut cells = Cells([0; 16]);
    cells.0[..args.len()].copy_from_slice(args);
    n.call(native, &mut cells, args.len(), returns).0
}

fn current_weather(n: &Natives<'_>) -> Option<usize> {
    let current = n.call(Native::GetWeather, &mut Cells([0; 16]), 0, 1).0[0] as u32;
    WEATHERS.iter().position(|&(_, name)| hash(name) == current)
}

fn destination_coords(destination: Destination) -> [f32; 3] {
    match destination {
        Destination::Airport => [-2860.3, -273.3, 5.0],
        Destination::Beach => [2201.70, 1547.74, 2.58],
        Destination::Downtown => [-652.87, -182.82, 2.39],
        Destination::GolfIsland => [723.04, 2385.31, 6.41],
    }
}

fn spawn_position(n: &Natives<'_>, vehicle: &Vehicle) -> Result<([f32; 3], f32), String> {
    let ped = n.player();
    let [x, y, z] = n.coords(ped);
    let mut args = Cells([0; 16]);
    args.0[..2].copy_from_slice(&ped);
    let heading = f32::from_bits(n.call(Native::GetHeading, &mut args, 2, 1).0[0] as u32);
    if ![x, y, z, heading].iter().all(|v| v.is_finite()) {
        return Err("Vehicle spawn point unavailable".into());
    }
    let distance = match vehicle.category {
        VehicleCategory::Helicopters | VehicleCategory::Planes => 15.0,
        VehicleCategory::Boats => 8.0,
        _ => 6.0,
    };
    let (sin, cos) = heading.sin_cos();
    let mut at = [x - sin * distance, y + cos * distance, z];
    if vehicle.category == VehicleCategory::Boats {
        let mut water = f32::NAN;
        args.0[0] = u64::from(at[0].to_bits()) | (u64::from(at[1].to_bits()) << 32);
        args.0[1] = u64::from((z + 2.0).to_bits());
        args.0[2] = (&mut water as *mut f32) as u64;
        if n.call(Native::GetWaterHeight, &mut args, 3, 1).0[0] == 0 || !water.is_finite() {
            return Err("Face nearby water to spawn a boat".into());
        }
        at[2] = water + 0.3;
    }
    Ok((at, heading))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_wanted_restores_zero_and_otherwise_keeps_the_player_cap() {
        let cases = [
            ("never wanted overrides a custom cap", true, 3, 0),
            ("never wanted overrides the default cap", true, DEFAULT_MAX_WANTED, 0),
            ("custom cap survives", false, 3, 3),
            ("default cap survives", false, DEFAULT_MAX_WANTED, DEFAULT_MAX_WANTED),
        ];
        for (name, never_wanted, wanted_max, want) in cases {
            assert_eq!(menu_wanted_cap(never_wanted, wanted_max), want, "case {name}");
        }
    }
}
