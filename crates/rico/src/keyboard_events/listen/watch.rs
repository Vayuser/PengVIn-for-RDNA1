//! Two process-wide 4-byte hardware write watchpoints (`pengvin_linux::watchpoint`) over
//! `perf_event_open`: no thread suspension and no debug-register context edits. Each trap records

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use pengvin_linux::fault;
use pengvin_linux::watchpoint::{self, Hit, Kind, Width};

static HITS: [AtomicU64; 8192] = [const { AtomicU64::new(0) }; 8192];
static COUNT: AtomicUsize = AtomicUsize::new(0);
static STACKS: [[AtomicU64; 32]; 6] = [const { [const { AtomicU64::new(0) }; 32] }; 6];

fn on_hit(hit: &Hit) {
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    if n < HITS.len() {
        HITS[n].store(hit.regs.rip, Ordering::Relaxed);
    }
    if n.is_multiple_of(64) && n / 64 < STACKS.len() {
        let slot = &STACKS[n / 64];
        slot[0].store(hit.regs.rip, Ordering::Relaxed);
        let rsp = hit.regs.rsp as usize;
        let mut word = [0u8; 8];
        for (i, w) in slot.iter().enumerate().skip(1) {
            let val = rsp
                .checked_add((i - 1) * 8)
                .filter(|&at| fault::read(at, &mut word))
                .map(|_| u64::from_le_bytes(word))
                .unwrap_or(0);
            w.store(val, Ordering::Relaxed);
        }
    }
}

fn watch_points(base: usize, what: &'static str, points: [usize; 2], duration: Duration) -> (usize, usize, Vec<(u64, usize)>) {
    COUNT.store(0, Ordering::Relaxed);
    for slot in &STACKS {
        slot[0].store(0, Ordering::Relaxed);
    }

    let mut guards = Vec::new();
    let mut threads = 0usize;
    for &at in &points {
        if at == 0 {
            continue;
        }
        match watchpoint::watch_process(at as u64, Kind::Write, Width::Four, on_hit) {
            Ok(guard) => {
                threads = threads.max(guard.armed_threads());
                guards.push(guard);
            }
            Err(e) => {
                tracing::warn!(
                    target: "rico::listen",
                    what,
                    at = format_args!("{at:#x}"),
                    error = %e,
                    "listen: failed to arm hardware watchpoint"
                );
            }
        }
    }
    if guards.is_empty() {
        return (0, 0, Vec::new());
    }

    std::thread::sleep(duration);
    drop(guards);

    let n = COUNT.load(Ordering::Acquire).min(HITS.len());
    let image = |rip: u64| {
        let off = (rip as usize).wrapping_sub(base);
        if off < 0x800_0000 {
            format!("{:x}", 0x1_4000_0000 + off)
        } else {
            format!("ours:{rip:#x}")
        }
    };
    let mut counts: Vec<(u64, usize)> = Vec::new();
    for h in HITS.iter().take(n) {
        let rip = h.load(Ordering::Relaxed);
        match counts.iter_mut().find(|c| c.0 == rip) {
            Some(c) => c.1 += 1,
            None => counts.push((rip, 1)),
        }
    }
    let writers: Vec<String> = counts
        .iter()
        .map(|&(r, c)| format!("{}x{c}", image(r)))
        .collect();
    tracing::info!(
        target: "rico::listen",
        what,
        at = format_args!("{:#x}", points[0]),
        threads,
        writes = n,
        writers = %writers.join(" "),
        "listen: writes in {:.1} s (instruction after each)",
        duration.as_secs_f64()
    );
    for slot in &STACKS {
        let rip = slot[0].load(Ordering::Relaxed);
        if rip == 0 {
            continue;
        }
        let calls: Vec<String> = slot
            .iter()
            .skip(1)
            .map(|w| w.load(Ordering::Relaxed) as usize)
            .filter(|&v| v > base + 0x1000 && v < base + 0x600_0000)
            .map(|v| format!("{:x}", 0x1_4000_0000 + (v - base)))
            .collect();
        tracing::info!(
            target: "rico::listen",
            at = %image(rip),
            stack = %calls.join(" "),
            "listen: a writer's stack (code addresses on it)"
        );
    }
    (threads, n, counts)
}

pub(super) fn watch(base: usize) {
    let Some((what, points)) = crate::turn::watch_targets() else {
        tracing::warn!(
            target: "rico::listen",
            "listen: the player's look state is not known yet; nothing watched"
        );
        return;
    };
    let _ = watch_points(base, what, points, Duration::from_secs(3));
}
