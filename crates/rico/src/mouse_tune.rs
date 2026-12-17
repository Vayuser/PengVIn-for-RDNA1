use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

const BUILT_IN: &str = include_str!("../../../config/mouse-tune.txt");

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tune {
    pub turn_deg_per_count: f32,
    pub turn_y_ratio: f32,
    pub turn_aim_mult: f32,
    pub turn_invert_y: bool,
    pub turn_recentre_hold: f32,
    pub turn_vehicle_hold: f32,
    pub minigame_tap_step: f32,
    pub minigame_tap_fall: f32,
    pub lockon_flick_counts: f32,
    pub lockon_flick_ms: f32,
    pub sens: Option<f32>,
    pub aim_sens: Option<f32>,
    pub y_ratio: f32,
    pub smoothing: f32,
    pub full_speed: f32,
    pub deadzone: f32,
    pub curve: f32,
}

const UNSET: Tune = Tune {
    turn_deg_per_count: 0.022,
    turn_y_ratio: 1.0,
    turn_aim_mult: 0.7,
    turn_invert_y: false,
    turn_recentre_hold: 2.0,
    turn_vehicle_hold: 1.0,
    minigame_tap_step: 0.06,
    minigame_tap_fall: 0.15,
    lockon_flick_counts: 50.0,
    lockon_flick_ms: 120.0,
    sens: None,
    aim_sens: None,
    y_ratio: 1.0,
    smoothing: 0.0,
    full_speed: 5000.0,
    deadzone: 0.16,
    curve: 1.0,
};

fn parse(text: &str) -> Tune {
    checked(text).0
}

pub fn valid(text: &str) -> bool {
    checked(text).1
}

fn checked(text: &str) -> (Tune, bool) {
    let mut t = UNSET;
    let mut valid = true;
    let mut any = false;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() { continue; }
        any = true;
        let Some((key, value)) = line.split_once('=') else {
            valid = false;
            continue;
        };
        let Ok(v) = value.trim().parse::<f32>() else {
            valid = false;
            continue;
        };
        if !v.is_finite() {
            valid = false;
            continue;
        }
        match key.trim() {
            "turn_deg_per_count" if v > 0.0 && v < 10.0 => t.turn_deg_per_count = v,
            "turn_y_ratio" if v > 0.0 => t.turn_y_ratio = v,
            "turn_aim_mult" if v > 0.0 => t.turn_aim_mult = v,
            "turn_invert_y" => t.turn_invert_y = v != 0.0,
            "turn_recentre_hold" if (0.0..=60.0).contains(&v) => t.turn_recentre_hold = v,
            "turn_vehicle_hold" if (0.0..=60.0).contains(&v) => t.turn_vehicle_hold = v,
            "minigame_tap_step" if v > 0.0 && v <= 1.0 => t.minigame_tap_step = v,
            "minigame_tap_fall" if (0.0..=10.0).contains(&v) => t.minigame_tap_fall = v,
            "lockon_flick_counts" if (5.0..=2000.0).contains(&v) => t.lockon_flick_counts = v,
            "lockon_flick_ms" if (16.0..=1000.0).contains(&v) => t.lockon_flick_ms = v,
            "sens" if v >= 0.0 => t.sens = Some(v.max(0.01)),
            "aim_sens" if v >= 0.0 => t.aim_sens = Some(v.max(0.05)),
            "y_ratio" if v >= 0.0 => t.y_ratio = v.max(0.05),
            "smoothing" if v >= 0.0 => t.smoothing = v.min(0.9),
            "full_speed" if v >= 0.0 => t.full_speed = v.max(50.0),
            "deadzone" if v >= 0.0 => t.deadzone = v.min(0.9),
            "curve" if v >= 0.0 => t.curve = v.clamp(0.2, 5.0),
            _ => valid = false
        }
    }
    (t, valid && any)
}

struct Live {
    tune: Tune,
    checked: Option<Instant>,
    modified: Option<SystemTime>,
}

impl Live {
    fn new() -> Self {
        Self {
            tune: parse(BUILT_IN),
            checked: None,
            modified: None,
        }
    }

    fn reload(&mut self, modified: SystemTime, read: impl FnOnce() -> std::io::Result<String>) {
        if self.modified == Some(modified) {
            return;
        }
        if let Ok(text) = read() {
            self.tune = parse(&text);
            self.modified = Some(modified);
            tracing::info!(target: "turn", tune = ?self.tune, "mouse tuning (re)read");
        }
    }
}

static LIVE: LazyLock<Mutex<Live>> = LazyLock::new(|| Mutex::new(Live::new()));

pub fn current() -> Tune {
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(path) = &crate::settings::settings().mouse_tune else {
        return live.tune;
    };
    let now = Instant::now();
    if live.checked.is_some_and(|at| now.duration_since(at) < Duration::from_secs(1)) {
        return live.tune;
    }
    live.checked = Some(now);
    if let Ok(modified) = std::fs::metadata(path).and_then(|m| m.modified()) {
        live.reload(modified, || std::fs::read_to_string(path));
    }
    live.tune
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_read_retries_the_same_timestamp_until_loaded() {
        let mut live = Live::new();
        let initial = live.tune;
        let modified = SystemTime::UNIX_EPOCH;

        live.reload(modified, || Err(std::io::ErrorKind::Interrupted.into()));
        assert_eq!(live.tune, initial);

        live.reload(modified, || Ok("sens = 3.75".into()));
        assert_eq!(live.tune.sens, Some(3.75));
        live.reload(modified, || panic!("unchanged file was read again"));
    }
}
