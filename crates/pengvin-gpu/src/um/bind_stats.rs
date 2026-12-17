use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Site {
    Map,
    Unmap,
    ImageShow,
    ImageHide,
    KeepCpu,
    Capture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    QueuePoint,
    Other,
    List(Site),
}

const WHYS: [Why; 8] = [
    Why::QueuePoint,
    Why::Other,
    Why::List(Site::Map),
    Why::List(Site::Unmap),
    Why::List(Site::ImageShow),
    Why::List(Site::ImageHide),
    Why::List(Site::KeepCpu),
    Why::List(Site::Capture),
];

impl Why {
    fn index(self) -> usize {
        match self {
            Why::QueuePoint => 0,
            Why::Other => 1,
            Why::List(site) => 2 + site as usize,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Why::QueuePoint => "queue_point",
            Why::Other => "other",
            Why::List(Site::Map) => "list_map",
            Why::List(Site::Unmap) => "list_unmap",
            Why::List(Site::ImageShow) => "list_image_show",
            Why::List(Site::ImageHide) => "list_image_hide",
            Why::List(Site::KeepCpu) => "list_keep_cpu",
            Why::List(Site::Capture) => "list_capture",
        }
    }
}

thread_local! {
    static SUBMITTING: Cell<u32> = const { Cell::new(0) };
}

pub(crate) struct Submitting(());

impl Drop for Submitting {
    fn drop(&mut self) {
        if pengvin_probe::ON {
            SUBMITTING.with(|s| s.set(s.get().saturating_sub(1)));
        }
    }
}

pub(crate) fn submitting() -> Submitting {
    if pengvin_probe::ON {
        SUBMITTING.with(|s| s.set(s.get() + 1));
    }
    Submitting(())
}

const WHO: [&str; 4] = ["title_submit", "title", "other_submit", "other"];

pub(crate) fn who() -> usize {
    use pengvin_linux::thread::{Class, current_class};
    let title = matches!(
        current_class(),
        Some(Class::Title { .. } | Class::TitleRecording)
    );
    let submitting = SUBMITTING.with(Cell::get) > 0;
    usize::from(!title) * 2 + usize::from(!submitting)
}

pub(crate) struct Tally {
    cells: [[[AtomicU64; 3]; 4]; 8],
}

type Counts = [[[u64; 3]; 4]; 8];

impl Tally {
    pub(crate) const fn new() -> Self {
        Self {
            cells: [const { [const { [const { AtomicU64::new(0) }; 3] }; 4] }; 8],
        }
    }

    pub(crate) fn add(&self, why: Why, who: usize, entries: u64, ns: u64) {
        let cell = &self.cells[why.index()][who];
        cell[0].fetch_add(1, Ordering::Relaxed);
        cell[1].fetch_add(entries, Ordering::Relaxed);
        cell[2].fetch_add(ns, Ordering::Relaxed);
    }

    fn take(&self) -> Counts {
        std::array::from_fn(|w| {
            std::array::from_fn(|t| {
                std::array::from_fn(|k| self.cells[w][t][k].swap(0, Ordering::Relaxed))
            })
        })
    }

    pub(crate) fn take_line(&self, frames: u64, window_ms: u64) -> String {
        line(&self.take(), frames, window_ms)
    }
}

fn line(counts: &Counts, frames: u64, window_ms: u64) -> String {
    let mut out = format!("frames={frames} window_ms={window_ms}");
    for (t, who) in WHO.into_iter().enumerate() {
        for why in WHYS {
            let [calls, entries, ns] = counts[why.index()][t];
            if calls == 0 {
                continue;
            }
            let why = why.name();
            out.push_str(&format!(
                " {who}_{why}_calls={calls} {who}_{why}_entries={entries} {who}_{why}_ms={:.1}",
                ns as f64 / 1e6
            ));
        }
    }
    out
}
