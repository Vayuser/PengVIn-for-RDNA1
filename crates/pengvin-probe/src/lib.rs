#![allow(clippy::missing_safety_doc)]

pub const ON: bool = cfg!(feature = "profiling");

pub static DEEP_ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub const NAME_THREAD: u32 = 0;
pub const NAME_CONTEXT: u32 = 192;

pub mod facts;
pub mod layout;

#[cfg(feature = "profiling")]
mod on;
#[cfg(feature = "profiling")]
pub use on::*;

#[cfg(not(feature = "profiling"))]
mod off;
#[cfg(not(feature = "profiling"))]
pub use off::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum SiteKind {
    Span = 1,
    Mark = 2,
    Gauge = 3,
    TallyTime = 4,
    TallyValue = 5,
    Timed = 6,
    Total = 7,
}

impl SiteKind {
    pub fn from_code(code: u32) -> Option<Self> {
        Some(match code {
            1 => Self::Span,
            2 => Self::Mark,
            3 => Self::Gauge,
            4 => Self::TallyTime,
            5 => Self::TallyValue,
            6 => Self::Timed,
            7 => Self::Total,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Boundary {
    Import = 0,
    D3d12x = 1,
    Vulkan = 2,
    Library = 3,
}

impl Boundary {
    pub fn name(self) -> &'static str {
        match self {
            Self::Import => "title to runtime",
            Self::D3d12x => "title to d3d12x",
            Self::Vulkan => "runtime to vulkan",
            Self::Library => "a library of the title's to runtime",
        }
    }

    pub fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Import,
            1 => Self::D3d12x,
            2 => Self::Vulkan,
            3 => Self::Library,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Wait {
    Mutex = 0,
    Condvar = 1,
    Object = 2,
    Fence = 3,
    Limiter = 4,
    Io = 5,
    Sleep = 6,
    Shown = 7,
    CriticalSection = 8,
    SrwLock = 9,
    ConditionVariable = 10,
    Address = 11,
    TitleMutex = 12,
    TitleEvent = 13,
    TitleSemaphore = 14,
}

impl Wait {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mutex => "mutex",
            Self::Condvar => "condvar",
            Self::Object => "object",
            Self::Fence => "the card",
            Self::Limiter => "frame limiter",
            Self::Io => "io",
            Self::Sleep => "the title's sleep",
            Self::Shown => "a present on screen",
            Self::CriticalSection => "the title's critical section",
            Self::SrwLock => "the title's srw lock",
            Self::ConditionVariable => "the title's condition variable",
            Self::Address => "the title's address wait",
            Self::TitleMutex => "mutex object",
            Self::TitleEvent => "event",
            Self::TitleSemaphore => "semaphore",
        }
    }

    pub fn placed(self) -> bool {
        matches!(self, Self::Mutex | Self::Condvar | Self::Fence | Self::Limiter | Self::Io | Self::Shown)
    }

    pub fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Mutex,
            1 => Self::Condvar,
            2 => Self::Object,
            3 => Self::Fence,
            4 => Self::Limiter,
            5 => Self::Io,
            6 => Self::Sleep,
            7 => Self::Shown,
            8 => Self::CriticalSection,
            9 => Self::SrwLock,
            10 => Self::ConditionVariable,
            11 => Self::Address,
            12 => Self::TitleMutex,
            13 => Self::TitleEvent,
            14 => Self::TitleSemaphore,
            _ => return None,
        })
    }
}
