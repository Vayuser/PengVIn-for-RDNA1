use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

const F3: u8 = 0x72;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Off,
    /// One line of small figures with no panel behind them: the frame rate, the frames shown with
    /// frame generation and the frame time.
    Mini,
    Fps,
    Frame,
    Full,
    Ultra,
}

impl Level {
    pub const ALL: [Level; 6] = [Level::Off, Level::Mini, Level::Fps, Level::Frame, Level::Full, Level::Ultra];
}

crate::choices!(Level {
    Level::Off => "Off",
    Level::Mini => "Mini",
    Level::Fps => "FPS",
    Level::Frame => "Frame timing",
    Level::Full => "Full",
    Level::Ultra => "Ultra",
});

/// The corner of the picture the performance HUD sits in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Corner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];

    pub fn right(self) -> bool {
        matches!(self, Corner::TopRight | Corner::BottomRight)
    }

    pub fn bottom(self) -> bool {
        matches!(self, Corner::BottomLeft | Corner::BottomRight)
    }
}

crate::choices!(Corner {
    Corner::TopLeft => "Top left",
    Corner::TopRight => "Top right",
    Corner::BottomLeft => "Bottom left",
    Corner::BottomRight => "Bottom right",
});

static LEVEL: AtomicU8 = AtomicU8::new(Level::Off as u8);
static WAS_DOWN: AtomicBool = AtomicBool::new(false);
static FLIGHT: Mutex<Option<Flight>> = Mutex::new(None);

struct Flight {
    previous: Level,
    now: fn() -> u64,
    changes: Vec<(u64, Level)>,
}

pub fn start(at: Level) {
    set(at);
}

/// Shows `at`. True when it is the player's level to keep: false during a benchmark flight, whose level is its own
/// and gives way to the one before it after the report.
pub fn set(at: Level) -> bool {
    change(|_| at).1
}

/// Steps to `next(level)`, and tells the level it is at and whether that is the player's (no flight), both read
/// under the flight lock so a flight starting at the same moment can't come between them.
fn change(next: impl FnOnce(Level) -> Level) -> (Level, bool) {
    let mut flight = FLIGHT.lock().unwrap_or_else(|error| error.into_inner());
    let at = next(level());
    if at != level() {
        LEVEL.store(at as u8, Ordering::Relaxed);
        if let Some(flight) = flight.as_mut() {
            flight.changes.push(((flight.now)(), at));
        }
    }
    (at, flight.is_none())
}

pub fn start_flight(now: fn() -> u64) {
    let mut flight = FLIGHT.lock().unwrap_or_else(|error| error.into_inner());
    let previous = level();
    LEVEL.store(Level::Ultra as u8, Ordering::Relaxed);
    *flight = Some(Flight { previous, now, changes: vec![(now(), Level::Ultra)] });
}

pub fn flight_changes() -> Vec<(u64, Level)> {
    FLIGHT.lock().unwrap_or_else(|error| error.into_inner())
        .as_ref().map_or_else(Vec::new, |flight| flight.changes.clone())
}

pub fn finish_flight() {
    let mut flight = FLIGHT.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(flight) = flight.take() {
        LEVEL.store(flight.previous as u8, Ordering::Relaxed);
    }
}

pub fn level() -> Level {
    Level::ALL[usize::from(LEVEL.load(Ordering::Relaxed)) % Level::ALL.len()]
}

/// Told each level F3 steps to outside a benchmark flight, to save it (`display.perf_hud`).
static ON_PRESS: OnceLock<fn(Level)> = OnceLock::new();
static ON_CAPTURE: OnceLock<fn()> = OnceLock::new();

pub fn on_capture(capture: fn()) {
    let _ = ON_CAPTURE.set(capture);
}

pub fn on_press(keep: fn(Level)) {
    let _ = ON_PRESS.set(keep);
}

pub fn poll_keys(down: &[u8]) {
    poll(down, ON_PRESS.get().copied());
}

fn poll(down: &[u8], keep: Option<fn(Level)>) {
    let is_down = down.contains(&F3);
    if !WAS_DOWN.swap(is_down, Ordering::Relaxed) && is_down {
        if down.iter().any(|key| matches!(key, 0x10 | 0xa0 | 0xa1))
            && let Some(capture) = ON_CAPTURE.get()
        {
            capture();
            return;
        }
        let (now, players) = change(|level| Level::ALL[(level as usize + 1) % Level::ALL.len()]);
        tracing::info!(level = ?now, "performance HUD");
        if players && let Some(keep) = keep {
            keep(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_offers_every_hud_level() {
        let crate::config::Shape::Choice { options, .. } = <Level as crate::config::Setting>::shape() else {
            panic!("display.perf_hud is not a choice");
        };
        assert_eq!(options.len(), Level::ALL.len(), "one choice per HUD level");
        let labels: Vec<&str> = options.iter().map(|choice| choice.label).collect();
        assert!(labels.contains(&"Ultra"), "the config does not offer the Ultra level: {labels:?}");
    }

    static KEPT: Mutex<Vec<Level>> = Mutex::new(Vec::new());

    fn keep(level: Level) {
        KEPT.lock().unwrap().push(level);
    }

    #[test]
    fn each_press_steps_once_wraps_and_is_kept_outside_a_flight() {
        let start = level();
        set(Level::Off);
        let steps = [Level::Mini, Level::Fps, Level::Frame, Level::Full, Level::Ultra, Level::Off];
        for expected in steps {
            poll(&[F3], Some(keep));
            poll(&[F3], Some(keep));
            poll(&[], Some(keep));
            assert_eq!(level(), expected);
        }
        assert_eq!(*KEPT.lock().unwrap(), steps, "each press outside a flight is kept once");
        assert!(set(Level::Full), "a level set outside a flight is the player's");
        start_flight(|| 42);
        assert_eq!(level(), Level::Ultra);
        poll(&[F3], Some(keep));
        poll(&[], Some(keep));
        assert_eq!(flight_changes(), [(42, Level::Ultra), (42, Level::Off)]);
        assert_eq!(KEPT.lock().unwrap().len(), steps.len(), "a press in a flight is not kept");
        assert!(!set(Level::Fps), "a level set in a flight is the flight's");
        finish_flight();
        assert_eq!(level(), Level::Full);
        set(start);
    }
}
