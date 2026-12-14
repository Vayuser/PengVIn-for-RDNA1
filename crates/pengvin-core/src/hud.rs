use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

const F3: u8 = 0x72;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Off,
    Fps,
    Frame,
    Full,
}

impl Level {
    const ALL: [Level; 4] = [Level::Off, Level::Fps, Level::Frame, Level::Full];
}

crate::choices!(Level {
    Level::Off => "Off",
    Level::Fps => "FPS",
    Level::Frame => "Frame timing",
    Level::Full => "Full",
});

static LEVEL: AtomicU8 = AtomicU8::new(Level::Off as u8);
static WAS_DOWN: AtomicBool = AtomicBool::new(false);

pub fn start(at: Level) {
    LEVEL.store(at as u8, Ordering::Relaxed);
}

pub fn level() -> Level {
    Level::ALL[usize::from(LEVEL.load(Ordering::Relaxed)) % Level::ALL.len()]
}

pub fn poll_keys(down: &[u8]) {
    let is_down = down.contains(&F3);
    if is_down && !WAS_DOWN.swap(is_down, Ordering::Relaxed) {
        let next = (level() as usize + 1) % Level::ALL.len();
        LEVEL.store(next as u8, Ordering::Relaxed);
        tracing::info!(level = ?level(), "performance HUD");
    }
    WAS_DOWN.store(is_down, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_press_steps_once_and_wraps() {
        let start = level();
        for step in 1..=4 {
            poll_keys(&[F3]);
            poll_keys(&[F3]);
            poll_keys(&[]);
            assert_eq!(level(), Level::ALL[(start as usize + step) % 4]);
        }
    }
}
