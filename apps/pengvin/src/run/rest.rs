use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::process::{Command, ExitCode, Stdio};

use super::channel::{Channel, Message};
use super::child;
use super::failure::{At, Failure};
use super::plan::{Plan, Steps};
use super::precompile::{self, Passed};
use super::report::Reporter;
use super::spec::{Prepared, Spec, Unit};
use crate::settings::Precompile;

const UNIT: &str = "pengvin-rest";

pub fn stop() {
    let _ = Command::new("systemctl")
        .args(["--user", "stop", &format!("{UNIT}.scope")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub fn start(plan: &Plan, reporter: &Reporter) -> Result<(), Failure> {
    if !plan.scope {
        reporter.note("shaders: no systemd here to keep a background pass apart; what is left compiles on the next run");
        return Ok(());
    }
    let steps = Steps {
        scoped: false,
        ..plan.steps()
    };
    let spec = Spec {
        unit: Some(Unit {
            name: UNIT.to_owned(),
            memory_mib: plan.memory_max_mib,
            swap: plan.settings.run.swap_max,
            stop_within_s: Some(10),
        }),
        exe: plan.exe.clone(),
        command: "rest",
        env: BTreeMap::new(),
        handoff: steps,
        channel: true,
        inherit: Vec::new(),
        tail: Vec::new(),
    };
    let Prepared {
        mut command,
        handoff,
        channel,
    } = spec.prepare()?;
    let path = plan.settings.paths.logs.join("rest.log");
    let log = File::create(&path).at(path.display())?;
    command.stdout(log.try_clone().at(path.display())?).stderr(log);
    command.spawn().at("starting the background pass")?;
    drop(command);
    drop(handoff);
    let Some((reader, writer)) = channel else {
        return Ok(());
    };
    drop(writer);
    let mut line = String::new();
    let _ = BufReader::new(reader).read_line(&mut line);
    if serde_json::from_str::<Message>(&line).is_ok_and(|message| message == Message::Started) {
        reporter.note("shaders: what is left compiles now, in the background");
    } else {
        reporter.note(&format!("shaders: the background pass did not start; {} has why", path.display()));
    }
    Ok(())
}

pub fn rest(steps: &Steps, channel: Channel) -> ExitCode {
    let _watch = child::watch();
    unsafe {
        let idle = libc::sched_param { sched_priority: 0 };
        if libc::sched_setscheduler(0, libc::SCHED_IDLE, &idle) != 0 {
            libc::setpriority(libc::PRIO_PROCESS, 0, 19);
        }
    }
    channel.send(&Message::Started);
    drop(channel);
    let reporter = Reporter::new(false);
    match precompile::pass(steps, Precompile::All, None, &reporter, None) {
        Ok(Passed::Done) => ExitCode::SUCCESS,
        Ok(Passed::Interrupted) => ExitCode::from(130),
        Ok(Passed::Failed) => ExitCode::FAILURE,
        Err(failure) => {
            reporter.refused(std::slice::from_ref(&failure));
            ExitCode::from(failure.code())
        }
    }
}
