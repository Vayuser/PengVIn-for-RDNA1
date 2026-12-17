use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

const PAGE: u64 = 64 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Copy,
    Direct,
    Committed,
    Released,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Hidden,
    At(u64),
    Pages(u64),
    Pool(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub to: u64,
    pub len: u64,
    pub source: Source,
}

impl Range {
    fn joins(&self, next: &Range) -> bool {
        self.to.wrapping_add(self.len) == next.to
            && match (self.source, next.source) {
                (Source::Hidden, Source::Hidden) => true,
                (Source::At(a), Source::At(b)) => a.wrapping_add(self.len) == b,
                (Source::Pages(a), Source::Pages(b)) => a.wrapping_add(self.len / PAGE) == b,
                _ => false,
            }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Runs {
    last: Option<Range>,
    pages: u64,
    runs: u64,
}

impl Runs {
    fn add(&mut self, r: Range) {
        self.pages += r.len.div_ceil(PAGE);
        if let Some(last) = self.last.as_mut()
            && last.joins(&r)
        {
            last.len += r.len;
            return;
        }
        self.runs += 1;
        self.last = Some(r);
    }
}

fn walk(ranges: impl IntoIterator<Item = Range>) -> Runs {
    let mut runs = Runs::default();
    for r in ranges.into_iter().filter(|r| r.len != 0) {
        runs.add(r);
    }
    runs
}

struct Tally {
    frames: AtomicU64,
    pages: [AtomicU64; 4],
    runs: [AtomicU64; 4],
    left_out: [AtomicU64; 3],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    frames: u64,
    pages: [u64; 4],
    runs: [u64; 4],
    cpu_only_shows: u64,
    cpu_only_hides: u64,
    cpu_only_pages: u64,
    window_ms: u64,
}

impl Tally {
    const fn new() -> Self {
        Self {
            frames: AtomicU64::new(0),
            pages: [const { AtomicU64::new(0) }; 4],
            runs: [const { AtomicU64::new(0) }; 4],
            left_out: [const { AtomicU64::new(0) }; 3],
        }
    }

    fn count(&self, kind: Kind, runs: &Runs) {
        self.pages[kind as usize].fetch_add(runs.pages, Ordering::Relaxed);
        self.runs[kind as usize].fetch_add(runs.runs, Ordering::Relaxed);
    }

    fn frame(&self) {
        self.frames.fetch_add(1, Ordering::Relaxed);
    }

    fn take(&self, left_out: [u64; 3]) -> Counts {
        let [shows, hides, bytes] = [0, 1, 2].map(|i| left_out[i].saturating_sub(self.left_out[i].swap(left_out[i], Ordering::Relaxed)));
        Counts {
            frames: self.frames.swap(0, Ordering::Relaxed),
            pages: [0, 1, 2, 3].map(|i| self.pages[i].swap(0, Ordering::Relaxed)),
            runs: [0, 1, 2, 3].map(|i| self.runs[i].swap(0, Ordering::Relaxed)),
            cpu_only_shows: shows,
            cpu_only_hides: hides,
            cpu_only_pages: bytes / PAGE,
            window_ms: 0,
        }
    }
}

static TALLY: Tally = Tally::new();
static STARTED_AT: OnceLock<Instant> = OnceLock::new();
static LAST_LOGGED_MS: AtomicU64 = AtomicU64::new(UNSTARTED);
const UNSTARTED: u64 = u64::MAX;
const WINDOW_MS: u64 = 5_000;

fn claim_window(last: &AtomicU64, now_ms: u64) -> Option<u64> {
    let prev = last.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < WINDOW_MS {
        return None;
    }
    last.compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed).ok().map(|prev| now_ms - prev)
}

fn window_line(c: &Counts) -> String {
    format!(
        "frames={} copy_pages={} copy_runs={} direct_pages={} direct_runs={} committed_pages={} committed_runs={} \
         released_pages={} released_runs={} cpu_only_shows={} cpu_only_hides={} cpu_only_pages={} window_ms={}",
        c.frames,
        c.pages[0],
        c.runs[0],
        c.pages[1],
        c.runs[1],
        c.pages[2],
        c.runs[2],
        c.pages[3],
        c.runs[3],
        c.cpu_only_shows,
        c.cpu_only_hides,
        c.cpu_only_pages,
        c.window_ms
    )
}

fn maybe_log_window_at(tally: &Tally, last_ms: &AtomicU64, now_ms: u64, left_out: impl FnOnce() -> [u64; 3]) -> Option<Counts> {
    let window_ms = claim_window(last_ms, now_ms)?;
    let mut w = tally.take(left_out());
    w.window_ms = window_ms;
    tracing::info!("stats: mappings {}", window_line(&w));
    Some(w)
}

fn tick_at(tally: &Tally, last_ms: &AtomicU64, now_ms: u64, left_out: impl FnOnce() -> [u64; 3]) -> Option<Counts> {
    if !pengvin_probe::ON {
        let started = last_ms.compare_exchange(UNSTARTED, now_ms, Ordering::Relaxed, Ordering::Relaxed).is_ok();
        let window_ms = if started { 0 } else { claim_window(last_ms, now_ms)? };
        return Some(Counts { window_ms, ..Counts::default() });
    }
    if last_ms.compare_exchange(UNSTARTED, now_ms, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let before = tally.take(left_out());
        tally.frame();
        tracing::info!("stats: mappings {}", window_line(&before));
        return Some(before);
    }
    tally.frame();
    maybe_log_window_at(tally, last_ms, now_ms, left_out)
}

pub(crate) fn frame_presented() {
    let start = STARTED_AT.get_or_init(Instant::now);
    if let Some(w) = tick(&TALLY, &LAST_LOGGED_MS, start.elapsed().as_millis() as u64) {
        crate::um::log_binds(w.frames, w.window_ms);
        if let Some(line) = crate::d3d12x::streamed::window_line() {
            tracing::info!("{line}");
        }
        if let Some(crate::d3d12x::descriptors::DescriptorBackend::Indexed(set_0)) =
            crate::d3d12x::backend::initialized().map(|b| &b.descriptors)
        {
            tracing::info!("{}", set_0.slot_line());
        }
    }
}

fn tick(tally: &Tally, last_ms: &AtomicU64, now_ms: u64) -> Option<Counts> {
    tick_at(tally, last_ms, now_ms, crate::cpu_only::left_out_totals)
}

fn counted(tally: &Tally, kind: Kind, ranges: impl IntoIterator<Item = Range>) {
    tally.count(kind, &walk(ranges));
}

pub fn asked(kind: Kind, ranges: impl IntoIterator<Item = Range>) {
    if !pengvin_probe::ON {
        return;
    }
    counted(&TALLY, kind, ranges);
}
