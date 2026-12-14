use std::sync::atomic::{AtomicBool, Ordering};

const GIB: usize = 1 << 30;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Console {
    #[default]
    SeriesX,
    SeriesS,
}

pengvin_core::choices!(Console {
    Console::SeriesX => "Series X",
    Console::SeriesS => "Series S",
});

impl Console {
    /// Title memory in bytes (GPU-optimal, standard); Series S has one range, 7,776 MiB.
    // shortcut: later updates gave Series S more; the title sizes nothing from this figure.
    pub const fn title_memory(self) -> (usize, usize) {
        match self {
            Console::SeriesX => (10 * GIB, 7 * GIB / 2),
            Console::SeriesS => (0, 7_776 << 20),
        }
    }

    /// The GPU's pipe configuration, which XOR swizzle addresses follow.
    pub const fn pipes(self) -> pengvin_formats::texture::Pipes {
        match self {
            Console::SeriesX => pengvin_formats::texture::Pipes::SERIES_X,
            Console::SeriesS => pengvin_formats::texture::Pipes::SERIES_S,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Console::SeriesX => "Xbox Series X",
            Console::SeriesS => "Xbox Series S",
        }
    }
}

static SERIES_S: AtomicBool = AtomicBool::new(false);

pub fn set(console: Console) {
    SERIES_S.store(console == Console::SeriesS, Ordering::Relaxed);
}

pub fn current() -> Console {
    if SERIES_S.load(Ordering::Relaxed) {
        Console::SeriesS
    } else {
        Console::SeriesX
    }
}
