#![warn(clippy::undocumented_unsafe_blocks)]

pub mod format;
pub mod names;
pub mod read;
#[cfg(feature = "record")]
pub mod record;
pub mod schema;
pub mod symbols;

pub const EXTENSION: &str = "pvprof";
