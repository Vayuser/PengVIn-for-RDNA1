use pengvin_probe::{now, raw_ns};

fn pair() -> (u64, u64) {
    (0..5)
        .map(|_| {
            let before = now();
            let at = raw_ns();
            let after = now();
            (after.wrapping_sub(before), before + after.wrapping_sub(before) / 2, at)
        })
        .min()
        .map_or((0, 0), |(_, ticks, at)| (ticks, at))
}

pub struct Clock {
    pub start: u64,
    first: (u64, u64),
    anchor: (u64, u64),
    rate: f64,
}

impl Clock {
    pub fn new() -> Self {
        let first = pair();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let anchor = pair();
        let rate = (anchor.1 - first.1) as f64 / (anchor.0 - first.0).max(1) as f64;
        Self { start: first.1, first, anchor, rate }
    }

    pub fn refresh(&mut self) {
        let anchor = pair();
        if anchor.0 > self.first.0 {
            self.rate = (anchor.1 - self.first.1) as f64 / (anchor.0 - self.first.0) as f64;
            self.anchor = anchor;
        }
    }

    pub fn at(&self, ticks: u64) -> u64 {
        let ahead = ticks.wrapping_sub(self.anchor.0) as i64 as f64 * self.rate;
        (self.anchor.1 as i64 + ahead as i64 - self.start as i64).max(0) as u64
    }

    pub fn span(&self, ticks: u64) -> u64 {
        (ticks as f64 * self.rate) as u64
    }

    pub fn since(&self, raw: u64) -> u64 {
        raw.saturating_sub(self.start)
    }
}
