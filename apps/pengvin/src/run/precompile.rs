use std::fs::File;
use std::path::PathBuf;

use pengvin_gpu::d3d12x::precompile::Left;
use serde::{Deserialize, Serialize};

use super::channel::Message;
use super::child;
use super::failure::Failure;
use super::plan::{GameDir, Stamp, Steps};
use super::report::{Event, Phase, Reporter, Stage};
use super::spec::{Spec, Unit};
use crate::settings::{Precompile, Settings};

const LAUNCHES: u32 = 64;

#[derive(Serialize, Deserialize)]
pub struct StepHandoff {
    pub settings: Settings,
    pub game: GameDir,
    pub stamp: Stamp,
    pub memory_mib: u64,
    pub work: Work,
}

#[derive(Serialize, Deserialize)]
pub enum Work {
    Pass { first_uses: bool, died: Option<i32> },
    Alone { which: String, spirv: Option<PathBuf> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Passed {
    Done,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    FirstUses,
    All,
}

pub fn left(steps: &Steps) -> Left {
    pengvin_gpu::d3d12x::precompile::left(&steps.settings.paths.cache, steps.stamp.inputs(steps.game.path()))
}

fn choose(wanted: Precompile, left: &Left) -> Option<Pass> {
    match wanted {
        Precompile::Off => None,
        Precompile::All if left.all => Some(Pass::All),
        Precompile::First | Precompile::All if left.first_uses => Some(Pass::FirstUses),
        Precompile::First | Precompile::All => None,
    }
}

pub fn step_spec(steps: &Steps, unit: Option<String>, work: Work) -> Spec<StepHandoff> {
    Spec {
        unit: unit.filter(|_| steps.scoped).map(|name| Unit {
            name,
            memory_mib: steps.memory_mib,
            swap: steps.settings.run.swap_max,
            stop_within_s: None,
        }),
        exe: steps.exe.clone(),
        command: "step",
        env: steps.env.clone(),
        handoff: StepHandoff {
            settings: steps.settings.clone(),
            game: steps.game.clone(),
            stamp: steps.stamp.clone(),
            memory_mib: steps.memory_mib,
            work,
        },
        channel: true,
        inherit: Vec::new(),
        tail: Vec::new(),
    }
}

pub fn pass(
    steps: &Steps,
    wanted: Precompile,
    unit: Option<&str>,
    reporter: &Reporter,
    log: Option<&File>,
) -> Result<Passed, Failure> {
    let left = left(steps);
    let Some(chosen) = choose(wanted, &left) else {
        if let Some(poisoned) = &left.poisoned {
            reporter.note(poisoned);
        }
        return Ok(Passed::Done);
    };
    reporter.event(Event::Phase {
        phase: Phase::Shaders,
        state: Stage::Started,
        code: None,
    });
    let mut died = None;
    let mut launches = 0;
    let passed = loop {
        let work = Work::Pass {
            first_uses: chosen == Pass::FirstUses,
            died: died.take(),
        };
        let spec = step_spec(steps, unit.map(|unit| format!("{unit}-{launches}")), work);
        launches += 1;
        let Some(ran) = child::run(&spec, reporter, log)? else {
            break Passed::Interrupted;
        };
        let last = ran.said.into_iter().rev().find(|message| {
            matches!(message, Message::Checkpoint | Message::Finished | Message::Failed { .. })
        });
        match last {
            _ if child::stopped() => break Passed::Interrupted,
            Some(Message::Finished) => break Passed::Done,
            Some(Message::Failed { why }) => {
                reporter.note(&format!("shaders: {why}"));
                break Passed::Failed;
            }
            _ if launches >= LAUNCHES => break Passed::Failed,
            Some(Message::Checkpoint) => {}
            _ => {
                reporter.note(&format!(
                    "shaders: the precompile step died (exit {}); it goes on without what it was compiling",
                    ran.exit.code()
                ));
                died = Some(ran.exit.code());
            }
        }
    };
    match passed {
        Passed::Done if chosen == Pass::FirstUses && left.all && steps.settings.run.rest => {
            reporter.note("shaders: the ones the game has used are ready; the others compile once it closes");
        }
        Passed::Done => {}
        Passed::Failed => reporter.note("shaders: precompiling stopped; what it did not reach compiles in game"),
        Passed::Interrupted => {
            reporter.note("shaders: precompiling interrupted; what it did not reach compiles in game");
        }
    }
    reporter.event(Event::Phase {
        phase: Phase::Shaders,
        state: Stage::Finished,
        code: (passed == Passed::Failed).then_some(1),
    });
    Ok(passed)
}
