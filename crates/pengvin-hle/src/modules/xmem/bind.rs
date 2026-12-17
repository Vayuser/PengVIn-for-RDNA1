use super::*;
use pengvin_gpu::host_rt::Hider;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Open,
    Replace,
    Close,
    Empty,
}

fn mode(physical: &Physical, op: &Op) -> Mode {
    match (physical.views.contains_key(&op.at), op.slice.is_some()) {
        (true, true) => Mode::Replace,
        (true, false) => Mode::Close,
        (false, true) => Mode::Open,
        (false, false) => Mode::Empty,
    }
}

fn compatible(first: &Op, next: &Op, n: usize) -> bool {
    first.at.checked_add(n * PAGE) == Some(next.at)
        && match (&first.slice, &next.slice) {
            (Some(a), Some(b)) => {
                Arc::ptr_eq(&a.section, &b.section) && a.index.checked_add(n) == Some(b.index)
            }
            (None, None) => true,
            _ => false,
        }
}

/// Pages mapped, runs of one section's consecutive pages, replacements, and spans handed to
/// unified memory together.
static CALLS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn counted(pages: usize, runs: usize, replacements: usize, spans: usize) {
    let pages = CALLS[0].fetch_add(pages as u64, Ordering::Relaxed) + pages as u64;
    if replacements != 0 {
        CALLS[2].fetch_add(replacements as u64, Ordering::Relaxed);
    }
    if spans != 0 {
        CALLS[3].fetch_add(spans as u64, Ordering::Relaxed);
    }
    let before = CALLS[1].fetch_add(runs as u64, Ordering::Relaxed);
    let after = before + runs as u64;
    if runs != 0 && (before == 0 || before.ilog2() != after.ilog2()) {
        tracing::info!(
            pages,
            runs = after,
            replacements = CALLS[2].load(Ordering::Relaxed),
            spans = CALLS[3].load(Ordering::Relaxed),
            "page mapping runs"
        );
    }
}

fn shown(ops: &[Op]) {
    let replaced: Vec<Slice> = {
        let mut physical = physical();
        ops.iter()
            .filter_map(|op| {
                let s = op.slice.as_ref()?;
                physical.put(op.at, s.clone())
            })
            .collect()
    };
    pengvin_gpu::um::keep_until_shown(replaced);
}

fn run(ops: &[Op], modes: &[Mode], by: Hider) -> bool {
    if modes[0] == Mode::Empty {
        return true;
    }
    let _call = super::history::Call::begin();
    let base = ops[0].at;
    let len = ops.len() * PAGE;
    let Some(first) = &ops[0].slice else {
        let gone = pengvin_gpu::um::hide_pages(base, len, by);
        let dropped: Vec<Slice> = {
            let mut physical = physical();
            ops.iter().filter_map(|op| physical.take(op.at)).collect()
        };
        pengvin_gpu::um::keep_until_shown(dropped);
        return gone;
    };
    first.section.settle(base);
    if !pengvin_gpu::um::show_pages(first.section.um, (first.index * PAGE) as u64, len, base) {
        return false;
    }
    shown(ops);
    if cfg!(feature = "diagnostics") {
        let replacements = modes.iter().filter(|&&m| m == Mode::Replace).count();
        counted(ops.len(), 1, replacements, 1);
    }
    true
}

fn same_kind(a: Mode, b: Mode) -> bool {
    a == b || matches!((a, b), (Mode::Open, Mode::Replace) | (Mode::Replace, Mode::Open))
}

fn opens(m: Mode) -> bool {
    matches!(m, Mode::Open | Mode::Replace)
}

fn runs(ops: &[Op], modes: &[Mode]) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut i = 0;
    while i < ops.len() {
        let mut j = i + 1;
        while j < ops.len() && same_kind(modes[i], modes[j]) && compatible(&ops[i], &ops[j], j - i) {
            j += 1;
        }
        ends.push(j);
        i = j;
    }
    ends
}

fn spans(ops: &[Op], modes: &[Mode]) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut i = 0;
    while i < ops.len() {
        let mut j = i + 1;
        if opens(modes[i]) {
            while j < ops.len()
                && opens(modes[j])
                && ops[i].at.checked_add((j - i) * PAGE) == Some(ops[j].at)
            {
                j += 1;
            }
        } else {
            while j < ops.len()
                && same_kind(modes[i], modes[j])
                && compatible(&ops[i], &ops[j], j - i)
            {
                j += 1;
            }
        }
        ends.push(j);
        i = j;
    }
    ends
}

fn refused(at: usize, pages: usize) {
    tracing::warn!(
        at = format_args!("{at:#x}"),
        pages,
        "the driver did not map pages in the table"
    );
}

fn show_span(ops: &[Op], modes: &[Mode], by: Hider) -> Vec<(usize, usize)> {
    let ends = runs(ops, modes);
    if ends.len() == 1 {
        if !run(ops, modes, by) {
            return vec![(0, ops.len())];
        }
        return Vec::new();
    }
    let _call = super::history::Call::begin();
    let mut starts = Vec::with_capacity(ends.len());
    let mut pieces = Vec::with_capacity(ends.len());
    let mut from = 0;
    for &end in &ends {
        let first = ops[from].slice.as_ref().expect("a span shows pages");
        first.section.settle(ops[from].at);
        starts.push(from);
        pieces.push((first.section.um, (first.index * PAGE) as u64, (end - from) * PAGE));
        from = end;
    }
    let mut failed = Vec::new();
    let mut k = 0;
    let mut calls = 0;
    while k < pieces.len() {
        let shown_now = pengvin_gpu::um::show_span(ops[starts[k]].at, &pieces[k..]);
        calls += 1;
        let done = k + shown_now;
        let a = starts[k];
        let b = if shown_now == 0 { a } else { ends[done - 1] };
        if b > a {
            shown(&ops[a..b]);
        }
        if done == pieces.len() {
            break;
        }
        failed.push((starts[done], ends[done] - starts[done]));
        k = done + 1;
    }
    if cfg!(feature = "diagnostics") {
        let replacements = modes.iter().filter(|&&m| m == Mode::Replace).count();
        counted(ops.len(), pieces.len(), replacements, calls);
    }
    failed
}

pub(super) fn apply(ops: Vec<Op>, by: Hider) -> bool {
    let modes: Vec<Mode> = {
        let physical = physical();
        ops.iter().map(|op| mode(&physical, op)).collect()
    };
    let mut ok = true;
    let mut i = 0;
    for j in spans(&ops, &modes) {
        if opens(modes[i]) {
            for (first, n) in show_span(&ops[i..j], &modes[i..j], by) {
                refused(ops[i + first].at, n);
                ok = false;
            }
        } else if !run(&ops[i..j], &modes[i..j], by) {
            refused(ops[i].at, j - i);
            ok = false;
        }
        i = j;
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(pages: usize) -> Arc<Section> {
        Arc::new(Section {
            handle: std::ptr::null_mut(),
            um: u32::MAX,
            pages,
            home: Mutex::new(Home { window: 0, settled: true }),
            store: std::sync::OnceLock::new(),
        })
    }

    fn op(at: usize, s: Option<(&Arc<Section>, usize)>) -> Op {
        Op::new(at, s.map(|(section, index)| Slice { section: section.clone(), index }))
    }

    const AT: usize = 0x100_0000_0000;

    #[test]
    fn a_span_runs_over_scattered_pages_and_sections_while_addresses_follow() {
        let (a, b) = (section(64), section(64));
        let ops = vec![
            op(AT, Some((&a, 7))),
            op(AT + PAGE, Some((&a, 3))),
            op(AT + 2 * PAGE, Some((&a, 4))),
            op(AT + 3 * PAGE, Some((&b, 5))),
            op(AT + 4 * PAGE, Some((&a, 9))),
        ];
        let modes = [Mode::Open, Mode::Replace, Mode::Open, Mode::Open, Mode::Replace];
        assert_eq!(spans(&ops, &modes), [5]);
        assert_eq!(runs(&ops, &modes), [1, 3, 4, 5]);
    }

    #[test]
    fn a_gap_in_addresses_or_a_hide_ends_a_span() {
        let a = section(64);
        let ops = vec![
            op(AT, Some((&a, 0))),
            op(AT + PAGE, Some((&a, 9))),
            op(AT + 3 * PAGE, Some((&a, 2))),
            op(AT + 4 * PAGE, None),
            op(AT + 5 * PAGE, None),
            op(AT + 6 * PAGE, None),
            op(AT + 7 * PAGE, Some((&a, 3))),
            op(AT + 8 * PAGE, Some((&a, 4))),
        ];
        let modes = [
            Mode::Open,
            Mode::Open,
            Mode::Replace,
            Mode::Close,
            Mode::Close,
            Mode::Empty,
            Mode::Open,
            Mode::Open,
        ];
        assert_eq!(spans(&ops, &modes), [2, 3, 5, 6, 8]);
        assert_eq!(runs(&ops, &modes), [1, 2, 3, 5, 6, 8]);
    }

    #[test]
    fn runs_keep_the_old_grouping() {
        let (a, b) = (section(64), section(64));
        let ops = vec![
            op(AT, Some((&a, 0))),
            op(AT + PAGE, Some((&a, 1))),
            op(AT + 2 * PAGE, Some((&b, 2))),
            op(AT + 3 * PAGE, Some((&b, 3))),
            op(AT + 4 * PAGE, Some((&b, 5))),
        ];
        let modes = [Mode::Open, Mode::Replace, Mode::Replace, Mode::Open, Mode::Open];
        assert_eq!(runs(&ops, &modes), [2, 4, 5]);
        assert_eq!(spans(&ops, &modes), [5]);
    }

    #[test]
    fn an_address_wrap_ends_a_span() {
        let a = section(4);
        let top = usize::MAX - PAGE + 1;
        let ops = vec![op(top, Some((&a, 0))), op(0, Some((&a, 1)))];
        let modes = [Mode::Open, Mode::Open];
        assert_eq!(spans(&ops, &modes), [1, 2]);
        assert_eq!(runs(&ops, &modes), [1, 2]);
    }
}
