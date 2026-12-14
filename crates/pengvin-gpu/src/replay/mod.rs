use std::path::PathBuf;
use std::time::Duration;

pub mod present;
pub use present::Image;

pub struct Options {
    pub capture: PathBuf,
    pub draws: Option<u64>,
    pub targets: bool,
    pub frames: Option<u32>,
    pub timeout: Duration,
}

pub struct Output {
    pub name: String,
    pub image: Image,
}

#[derive(Default)]
pub struct Report {
    pub frames: u32,
    pub draws: u64,
    pub programs: usize,
}
