use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use pengvin_probe::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Title = 0,
    Present = 1,
    Signal = 2,
    InlinePrologue = 3,
    Prologue = 4,
    Mover = 5,
    Urgent = 6,
    Other = 7,
}

const KINDS: usize = 8;
const NAMES: [&str; KINDS] = ["title", "present", "signal", "inline_prologue", "prologue", "mover", "urgent", "other"];

thread_local! {
    static NAMED: Cell<Kind> = const { Cell::new(Kind::Other) };
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    cfg!(feature = "diagnostics") && *ON.get_or_init(|| std::env::var("RADV_UM_STATS").is_ok_and(|v| !v.is_empty() && v != "0"))
}

pub(crate) fn naming(kind: Kind) -> Named {
    Named(on().then(|| NAMED.with(|n| n.replace(kind))))
}

pub(crate) struct Named(Option<Kind>);

impl Drop for Named {
    fn drop(&mut self) {
        if let Some(was) = self.0 {
            NAMED.with(|n| n.set(was));
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Batch {
    pub(crate) cmds: u32,
    pub(crate) waits: u32,
    pub(crate) signals: u32,
}

/// RADV splits a submission past 192 command buffers.
pub(crate) fn predicted_cs(batches: &[Batch]) -> u32 {
    let mut cs = 0;
    let mut group: Option<Batch> = None;
    for &b in batches {
        group = Some(match group {
            Some(g) if g.signals > 0 && (b.cmds > 0 || b.waits > 0) => {
                cs += u32::from(g.cmds > 0);
                b
            }
            Some(g) => Batch { cmds: g.cmds + b.cmds, waits: g.waits + b.waits, signals: g.signals + b.signals },
            None => b,
        });
    }
    cs + group.map_or(0, |g| u32::from(g.cmds > 0))
}


static COUNTS: [[AtomicU64; 4]; KINDS] = [const { [const { AtomicU64::new(0) }; 4] }; KINDS];

const SIGNAL: u8 = 1;
const LIST: u8 = 2;
static LAST: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static RIDES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

static BEHIND: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn behind(queued: bool, rode: bool) {
    if on() && queued {
        BEHIND[usize::from(!rode)].fetch_add(1, Ordering::Relaxed);
    }
}

fn step(last: u64, now: u8) -> (u64, bool, bool) {
    let (older, newer) = ((last >> 8) as u8, last as u8);
    let after = now == SIGNAL && newer == LIST;
    let between = now == LIST && newer == SIGNAL && older == LIST;
    (u64::from(newer) << 8 | u64::from(now), after, between)
}

pub(crate) fn sent(lane: usize, batches: &[Batch], inline: bool) {
    let named = NAMED.with(Cell::get);
    let kind = if inline && named == Kind::Title { Kind::InlinePrologue } else { named };
    let cs = predicted_cs(batches);
    let row = &COUNTS[kind as usize];
    for (n, v) in row.iter().zip([1, batches.len() as u64, u64::from(cs), u64::from(cs == 0)]) {
        n.fetch_add(v, Ordering::Relaxed);
    }
    let title = match kind {
        Kind::Signal => Some(SIGNAL),
        Kind::Title | Kind::InlinePrologue if batches.iter().any(|b| b.cmds > 0) => Some(LIST),
        _ => None,
    };
    if let (Some(now), Some(last)) = (title, LAST.get(lane)) {
        let mut after = false;
        let mut between = false;
        let _ = last.try_update(Ordering::Relaxed, Ordering::Relaxed, |was| {
            let (next, a, b) = step(was, now);
            (after, between) = (a, b);
            Some(next)
        });
        RIDES[0].fetch_add(u64::from(after), Ordering::Relaxed);
        RIDES[1].fetch_add(u64::from(between), Ordering::Relaxed);
    }
    report();
}

fn report() {
    static LAST: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else {
        return;
    };
    let now = Instant::now();
    let presents = super::backend::presents_completed();
    if last.is_some_and(|(at, _)| now.duration_since(at) < Duration::from_secs(5)) {
        return;
    }
    let was = last.replace((now, presents));
    drop(last);
    let rows: [[u64; 4]; KINDS] = std::array::from_fn(|k| std::array::from_fn(|c| COUNTS[k][c].swap(0, Ordering::Relaxed)));
    let Some((_, presents_then)) = was else {
        for n in RIDES.iter().chain(&BEHIND) {
            n.store(0, Ordering::Relaxed);
        }
        return;
    };
    let line = |c: usize| NAMES.iter().zip(&rows).map(|(name, r)| format!("{name}={}", r[c])).collect::<Vec<_>>().join(" ");
    tracing::info!(
        presents = presents.saturating_sub(presents_then),
        cs = rows.iter().map(|r| r[2]).sum::<u64>(),
        calls = %line(0),
        batches = %line(1),
        predicted_cs = %line(2),
        no_cs = %line(3),
        signals_after_a_list = RIDES[0].swap(0, Ordering::Relaxed),
        signals_between_two_lists = RIDES[1].swap(0, Ordering::Relaxed),
        signals_queued_behind_that_rode = BEHIND[0].swap(0, Ordering::Relaxed),
        signals_queued_behind_that_did_not = BEHIND[1].swap(0, Ordering::Relaxed),
        "sends by kind over 5 s, beside radv um: submits= (#755 P179)"
    );
}
