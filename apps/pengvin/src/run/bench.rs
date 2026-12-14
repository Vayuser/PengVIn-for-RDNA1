use std::fmt;
use std::process::ExitCode;

use pengvin_hle::settings::KeyScript;
use pengvin_loader::route::{Aim, Clock, Flights, Route, Text, Tours, Wheel};
use serde::Serialize;

use super::channel::Message;
use super::child::Exit;
use crate::settings::{Flag, Precompile, ScriptLayer, SettingsLayer};

const ENTER_AT_THE_MENU: &str = "3:Enter,8:Enter,13:Enter";
const SPIN_MS: u32 = 60_000;
const UNFINISHED: u8 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Bench {
    /// The seven stops of the tour, the camera turned once around at each: about 2 minutes.
    Tour,
    /// The tour, taking the pistol at each stop, then aiming and firing through the turn.
    Aim,
    /// One lap over downtown in a car: 320 s of the title's game time.
    Downtown,
    /// The camera turned for 60 s at the tour's downtown stop.
    Spin,
    /// The camera alone along the streets of six tour stops, then a fast straight road: 289 s.
    Flight,
}

impl Bench {
    fn script(self) -> ScriptLayer {
        let route = |route| ScriptLayer {
            route: Some(Some(route)),
            ..ScriptLayer::default()
        };
        let tour = |stops| ScriptLayer {
            clock: Some(Some(Clock::NOON)),
            ..route(Route::Tour(Text::BuiltIn(stops)))
        };
        match self {
            Self::Tour => tour(Tours::Tour),
            Self::Aim => ScriptLayer {
                aim: Some(Aim::Random),
                weapon_wheel: Some(Some(Wheel::At(0.0, 1.0))),
                ..tour(Tours::Tour)
            },
            Self::Downtown => route(Route::Downtown),
            Self::Spin => ScriptLayer {
                spin: Some(SPIN_MS),
                ..tour(Tours::Spin)
            },
            Self::Flight => route(Route::Flight(Text::BuiltIn(Flights::Streets))),
        }
    }

    pub fn flag(self) -> Flag {
        let mut layer = SettingsLayer::default();
        layer.audio.mute = Some(true);
        layer.display.hud = Some(false);
        layer.run.precompile = Some(Precompile::All);
        layer.dev.keys.menu = Some(Some(
            KeyScript::parse(ENTER_AT_THE_MENU).expect("the keys a bench presses at the menu"),
        ));
        layer.dev.script = ScriptLayer {
            exit_at_end: Some(true),
            ..self.script()
        };
        Flag {
            name: format!("--bench {}", pengvin_core::config::name(&self)),
            layer,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Verdict {
    Done,
    Lost { why: String },
    Unfinished,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Benched {
    pub bench: Bench,
    #[serde(flatten)]
    pub verdict: Verdict,
}

impl Benched {
    pub fn new(bench: Bench, said: &[Message]) -> Self {
        let verdict = said
            .iter()
            .find_map(|message| match message {
                Message::RouteDone => Some(Verdict::Done),
                Message::RouteLost { why } => Some(Verdict::Lost { why: why.clone() }),
                _ => None,
            })
            .unwrap_or(Verdict::Unfinished);
        Self { bench, verdict }
    }

    pub fn exit(&self, title: Exit) -> ExitCode {
        if self.verdict != Verdict::Done && title == Exit::Code(0) {
            ExitCode::from(UNFINISHED)
        } else {
            title.into()
        }
    }
}

impl fmt::Display for Benched {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bench {}: ", pengvin_core::config::name(&self.bench))?;
        match &self.verdict {
            Verdict::Done => f.write_str("done"),
            Verdict::Lost { why } => write!(f, "lost: {why}"),
            Verdict::Unfinished => f.write_str("the title closed before the route ended"),
        }
    }
}
