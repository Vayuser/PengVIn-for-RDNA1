use std::path::PathBuf;

use pengvin_core::config::Installed;
use pengvin_core::paths::Place;

use crate::frame_rate::Interval;
use crate::resolution::{Fsr4, Output, RenderScale};
use crate::script_hook::Script;

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub output: Option<Output>,
    pub render_scale: Option<RenderScale>,
    pub fsr4: Fsr4,
    pub frame_interval: Interval,
    pub hold_watchdog: bool,
    pub recording_threads: Option<u32>,
    pub recording_async_compute: crate::recording_threads::AsyncCompute,
    /// audio.controller_speaker off: the title's controller sounds stay in the main mix.
    pub pad_speaker_off: bool,
    /// Frame generation is on: the script hook reads the title's camera for it.
    pub frame_generation: bool,
    pub separate_ui: bool,
    pub first_person: bool,
    pub mod_menu: Option<Place>,
    pub script: Option<Script>,
    pub benchmark_session: Option<Place>,
    pub geometry_probe: Option<Place>,
    pub geometry_probe_verify_candidates: bool,
}

/// Host session identity, the certificate's route and PE identities, and completed export states.
#[derive(Debug, serde::Deserialize)]
pub struct SessionView {
    pub session_id: String,
    pub certified_route_hash: String,
    pub certified_build_id: String,
    pub route_path: PathBuf,
    pub runs: Vec<SessionRun>,
}

#[derive(Debug, serde::Deserialize)]
pub struct SessionRun {
    pub run_id: String,
    pub state: SessionRunState,
    pub path: Option<PathBuf>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRunState {
    Saving,
    Saved,
    Failed,
}

static SETTINGS: Installed<Settings> = Installed::new();

pub fn install(settings: Settings) {
    SETTINGS.install(settings);
}

pub fn settings() -> &'static Settings {
    SETTINGS.get_or_install(Settings::default)
}
