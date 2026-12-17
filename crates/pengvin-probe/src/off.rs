pub use std::sync::{Condvar, Mutex, MutexGuard};

pub struct Off;

pub type Span = Off;
pub type Timer = Off;
pub type Waiting = Off;

impl Off {
    #[inline(always)]
    pub fn end(self) {}

    #[inline(always)]
    pub fn by(&mut self, _: u32) {}
}

#[derive(Debug, Default)]
pub struct By;

impl By {
    pub const fn new() -> Self {
        Self
    }

    #[inline(always)]
    pub fn note(&self) {}

    #[inline(always)]
    pub fn get(&self) -> u32 {
        0
    }
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub expand: Vec<String>,
}

pub fn attach(_: i32, _: Options) -> Result<(), String> {
    Err("this build has no probes".to_owned())
}

#[inline(always)]
pub fn attached() -> bool {
    false
}

#[inline(always)]
pub fn bare() -> bool {
    false
}

#[inline(always)]
pub fn enter(_: &str) {}

#[inline(always)]
pub fn leave() {}

#[inline(always)]
pub fn frame(_: u64) {}

#[inline(always)]
pub fn id() -> u64 {
    0
}

#[inline(always)]
pub fn driver_fact(_: u32, _: &[u64]) {}

#[inline(always)]
pub fn now() -> u64 {
    0
}

#[inline(always)]
pub fn origin() -> u64 {
    0
}

#[inline(always)]
pub fn raw_ns() -> u64 {
    0
}

#[inline(always)]
pub fn waiting(_: crate::Wait, _: u32, _: usize) -> Off {
    Off
}

#[inline(always)]
pub fn wrap(_: crate::Boundary, _: &str, target: usize) -> usize {
    target
}

/// # Safety
///
/// `table` is valid to read and write for `len` slots for the whole process, each slot the
/// address of a function of the title-facing ABI, and nothing else reads or writes the slots or
/// changes their pages' protection during the call.
#[inline(always)]
pub unsafe fn wrap_table(
    _: crate::Boundary,
    _: &str,
    _: *const *const (),
    _: usize,
    _: &dyn Fn(usize) -> Option<String>,
) {
}

#[inline(always)]
pub fn target(address: usize) -> usize {
    address
}

#[inline(always)]
pub fn image(_: usize, _: usize, _: &str) {}

#[inline(always)]
pub fn code(_: usize, _: usize, _: usize, _: &str) {}

#[inline(always)]
pub fn name(_: u32, _: u64, _: &str) {}

#[inline(always)]
pub fn context(_: &str, _: &str) {}

#[macro_export]
macro_rules! span {
    ($name:expr $(, $arg:expr)* $(,)?) => {{
        if false {
            let _ = ($(&$arg,)*);
        }
        $crate::Off
    }};
}

#[macro_export]
macro_rules! count {
    ($name:expr, $value:expr) => {
        if false {
            let _ = &$value;
        }
    };
}

#[macro_export]
macro_rules! total {
    ($name:expr, $value:expr) => {
        if false {
            let _ = &$value;
        }
    };
}

#[macro_export]
macro_rules! emit {
    ($name:ident { $($body:tt)* }) => {
        if false {
            let _ = $crate::facts::$name { $($body)* };
        }
    };
    ($name:ident { $($body:tt)* }, $list:expr) => {
        if false {
            let _ = ($crate::facts::$name { $($body)* }, $list);
        }
    };
}

#[macro_export]
macro_rules! tally {
    ($name:expr) => {
        $crate::Off
    };
    ($name:expr, $value:expr) => {
        if false {
            let _ = &$value;
        }
    };
}
