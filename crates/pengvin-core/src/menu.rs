use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use crate::menu_vehicles::{
    VEHICLE_CATEGORIES, VEHICLES, Vehicle, VehicleCategory, vehicle_by_model, vehicles_in,
};

pub const WEATHERS: [(&str, &str); 6] = [
    ("Sunny", "am_sunny"),
    ("Clear", "am_clear"),
    ("Cloudy", "am_clouds"),
    ("Overcast", "am_overcast"),
    ("Rain", "am_rain"),
    ("Fog", "am_fog"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Airport,
    Beach,
    Downtown,
    GolfIsland,
}

const DESTINATIONS: [(Destination, &str); 4] = [
    (Destination::Airport, "Airport"),
    (Destination::Beach, "Beach"),
    (Destination::Downtown, "Downtown"),
    (Destination::GolfIsland, "Golf Island"),
];

pub const CASH_STEP: i64 = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    GodToggle,
    ClearWanted,
    NeverWantedToggle,
    ClockStep(i32),
    WeatherStep(i32),
    Teleport(Destination),
    Spawn(&'static Vehicle),
    AddCash,
    Save,
    RepairVehicle,
    Heal,
}

const KEY_BACK: u8 = 0x08;
const KEY_ENTER: u8 = 0x0D;
const KEY_LEFT: u8 = 0x25;
const KEY_UP: u8 = 0x26;
const KEY_RIGHT: u8 = 0x27;
const KEY_DOWN: u8 = 0x28;
const KEY_MENU: u8 = 0x7A;
const INPUT_KEYS: [u8; 7] = [
    KEY_MENU, KEY_UP, KEY_DOWN, KEY_LEFT, KEY_RIGHT, KEY_ENTER, KEY_BACK,
];

const MAIN_TITLE: &str = "MOD MENU";
const MAIN_HINT: &str = "UP/DOWN MOVE   LEFT/RIGHT CHANGE   ENTER RUN   F11 CLOSE";
const SUBMENU_HINT: &str = "UP/DOWN MOVE   ENTER SPAWN   LEFT/BS BACK   F11 CLOSE";
const SUBMENU_WINDOW: usize = 11;

#[derive(Clone, Copy, Default)]
enum Row {
    #[default]
    Time,
    Weather,
    Teleport,
    Spawn,
    Cash,
    Save,
    God,
    Wanted,
    NeverWanted,
    RepairVehicle,
    Heal,
}

const ROWS: [Row; 11] = [
    Row::Time,
    Row::Weather,
    Row::Teleport,
    Row::Spawn,
    Row::Cash,
    Row::Save,
    Row::God,
    Row::Wanted,
    Row::NeverWanted,
    Row::RepairVehicle,
    Row::Heal,
];

pub struct Shown {
    pub title: String,
    pub hint: String,
    pub selected: usize,
    pub status: String,
    pub rows: Vec<String>,
}

#[derive(Clone, Copy)]
struct VehicleSubmenu {
    category: VehicleCategory,
    /// 0 is "< Back"; 1..=len are vehicles in `category`.
    selected: usize,
}

#[derive(Default)]
struct State {
    visible: bool,
    held: [bool; INPUT_KEYS.len()],
    selected: usize,
    destination: usize,
    category: usize,
    submenu: Option<VehicleSubmenu>,
    god: bool,
    never_wanted: bool,
    clock: Option<(u32, u32)>,
    weather: Option<usize>,
    status: String,
    requests: Vec<Request>,
}

pub fn cycle(index: usize, delta: i32, len: usize) -> usize {
    (index as i32 + delta).rem_euclid(len as i32) as usize
}

impl State {
    fn shown(&self) -> Shown {
        if let Some(sub) = self.submenu {
            let list: Vec<&'static Vehicle> = vehicles_in(sub.category).collect();
            let total = list.len() + 1;
            let selected = sub.selected.min(total - 1);
            let window = total.min(SUBMENU_WINDOW);
            let start = if selected + 1 > window {
                (selected + 1 - window).min(total - window)
            } else {
                0
            };
            let mut rows = Vec::with_capacity(window);
            for idx in start..(start + window) {
                if idx == 0 {
                    rows.push("< Back".into());
                } else {
                    rows.push(list[idx - 1].name.into());
                }
            }
            let pos = if selected == 0 {
                format!("{} vehicles", list.len())
            } else {
                format!("{selected}/{}", list.len())
            };
            return Shown {
                title: format!("SPAWN: {} ({pos})", sub.category.label()),
                hint: SUBMENU_HINT.into(),
                selected: selected - start,
                status: self.status.clone(),
                rows,
            };
        }
        let clock = self
            .clock
            .map_or_else(|| "--:--".into(), |(h, m)| format!("{h:02}:{m:02}"));
        let weather = self.weather.map_or("Live", |index| WEATHERS[index].0);
        Shown {
            title: MAIN_TITLE.into(),
            hint: MAIN_HINT.into(),
            selected: self.selected,
            status: self.status.clone(),
            rows: vec![
                format!("Time: < {clock} >"),
                format!("Weather: < {weather} >"),
                format!("Teleport to: < {} >", DESTINATIONS[self.destination].1),
                format!(
                    "Spawn: < {} >",
                    VEHICLE_CATEGORIES[self.category].label()
                ),
                "Add $1,000".into(),
                "Save game".into(),
                format!("God mode: {}", if self.god { "On" } else { "Off" }),
                "Clear wanted".into(),
                format!(
                    "Never wanted: {}",
                    if self.never_wanted { "On" } else { "Off" }
                ),
                "Repair vehicle".into(),
                "Heal to full".into(),
            ],
        }
    }

    fn key(&mut self, key: u8) {
        if key == KEY_MENU {
            self.visible = !self.visible;
            return;
        }
        if !self.visible {
            return;
        }
        if let Some(mut sub) = self.submenu {
            let count = vehicles_in(sub.category).count();
            let total = count + 1;
            match key {
                KEY_UP => {
                    sub.selected = cycle(sub.selected, -1, total);
                    self.submenu = Some(sub);
                }
                KEY_DOWN => {
                    sub.selected = cycle(sub.selected, 1, total);
                    self.submenu = Some(sub);
                }
                KEY_LEFT | KEY_BACK => {
                    self.submenu = None;
                }
                KEY_ENTER => {
                    if sub.selected == 0 {
                        self.submenu = None;
                    } else if let Some(vehicle) = vehicles_in(sub.category).nth(sub.selected - 1)
                        && self.requests.len() < 64
                    {
                        self.requests.push(Request::Spawn(vehicle));
                    }
                }
                _ => {}
            }
            return;
        }
        let delta = if matches!(key, KEY_UP | KEY_LEFT) {
            -1
        } else {
            1
        };
        let row = ROWS[self.selected];
        let request = match (key, row) {
            (KEY_UP | KEY_DOWN, _) => {
                self.selected = cycle(self.selected, delta, ROWS.len());
                return;
            }
            (KEY_LEFT | KEY_RIGHT, Row::Teleport) => {
                self.destination = cycle(self.destination, delta, DESTINATIONS.len());
                return;
            }
            (KEY_LEFT | KEY_RIGHT, Row::Spawn) => {
                self.category = cycle(self.category, delta, VEHICLE_CATEGORIES.len());
                return;
            }
            (KEY_ENTER, Row::Spawn) => {
                let category = VEHICLE_CATEGORIES[self.category];
                let selected = usize::from(vehicles_in(category).next().is_some());
                self.submenu = Some(VehicleSubmenu { category, selected });
                return;
            }
            (KEY_LEFT | KEY_RIGHT, Row::Time) => Request::ClockStep(delta),
            (KEY_LEFT | KEY_RIGHT, Row::Weather) => Request::WeatherStep(delta),
            (KEY_ENTER, Row::Teleport) => Request::Teleport(DESTINATIONS[self.destination].0),
            (KEY_ENTER, Row::Cash) => Request::AddCash,
            (KEY_ENTER, Row::Save) => Request::Save,
            (KEY_ENTER, Row::God) => Request::GodToggle,
            (KEY_ENTER, Row::Wanted) => Request::ClearWanted,
            (KEY_ENTER, Row::NeverWanted) => Request::NeverWantedToggle,
            (KEY_ENTER, Row::RepairVehicle) => Request::RepairVehicle,
            (KEY_ENTER, Row::Heal) => Request::Heal,
            _ => return,
        };
        // Input can arrive while the title has no running script tick.
        if self.requests.len() < 64 {
            self.requests.push(request);
        }
    }
}

static STORY_SAVES: AtomicU64 = AtomicU64::new(0);

pub fn story_save_committed(name: &str) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    if name
        .strip_prefix("SARC")
        .is_some_and(|id| id.len() == 4 && id.bytes().all(|b| b.is_ascii_digit()))
    {
        STORY_SAVES.fetch_add(1, Ordering::Release);
    }
}

pub fn story_saves() -> u64 {
    STORY_SAVES.load(Ordering::Acquire)
}

static MENU: Mutex<Option<State>> = Mutex::new(None);
/// Set once by [`start`]. Without `dev.mod_menu` it stays false and each hook the rest of the
/// port calls (`ready`, `captures`, `shown`, `story_save_committed`) returns on this one load.
static ON: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    MENU.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .map(f)
}

pub fn start() {
    *MENU.lock().unwrap_or_else(|e| e.into_inner()) = Some(State::default());
    ON.store(true, Ordering::Release);
}

pub fn ready() -> bool {
    ON.load(Ordering::Relaxed)
}

pub fn shown() -> Option<Shown> {
    if !ON.load(Ordering::Relaxed) {
        return None;
    }
    with(|state| state.visible.then(|| state.shown())).flatten()
}

pub fn captures(key: u8) -> bool {
    if !ON.load(Ordering::Relaxed) {
        return false;
    }
    INPUT_KEYS.contains(&key) && with(|state| key == KEY_MENU || state.visible).unwrap_or(false)
}

pub fn poll_keys(down: &[u8]) {
    with(|state| {
        for (index, key) in INPUT_KEYS.into_iter().enumerate() {
            let pressed = down.contains(&key);
            if pressed && !state.held[index] {
                state.key(key);
            }
            state.held[index] = pressed;
        }
    });
}

pub fn publish(
    god: bool,
    never_wanted: bool,
    clock: Option<(u32, u32)>,
    weather: Option<usize>,
    status: &str,
) {
    with(|state| {
        state.god = god;
        state.never_wanted = never_wanted;
        state.clock = clock;
        state.weather = weather;
        if state.status != status {
            status.clone_into(&mut state.status);
        }
    });
}

pub fn take_requests() -> Vec<Request> {
    with(|state| std::mem::take(&mut state.requests)).unwrap_or_default()
}
