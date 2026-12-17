mod fsr4;
pub mod mesa;
pub mod tool;

use std::path::PathBuf;
use std::process::ExitCode;

use crate::run::Reporter;
use crate::run::clock;
use crate::run::driver::{self, Driver};
use crate::run::failure::{At, Failure};
use crate::run::lock::{self, Holder};
use crate::settings::{Family, Resolved, Settings};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Step {
    Mesa,
    Fsr4,
}

#[derive(clap::Args)]
pub struct Args {
    #[command(flatten)]
    layers: crate::run::Layers,
    /// Only these. With none: both when the title runs on the patched RADV, neither on another driver.
    #[arg(value_enum, value_name = "STEP")]
    steps: Vec<Step>,
    /// Show what each step would do, and change nothing.
    #[arg(long)]
    dry_run: bool,
}

fn used(settings: &Settings, driver: &Driver) -> Vec<Step> {
    if driver.family != Family::Radv {
        return Vec::new();
    }
    let ours = driver.icd.as_deref() == Some(settings.paths.radv_icd().as_path());
    ours.then_some(Step::Mesa).into_iter().chain([Step::Fsr4]).collect()
}

fn setup(args: &Args, reporter: &Reporter) -> Result<(), Failure> {
    let resolved = args.layers.asked(Vec::new())?.resolve()?;
    let settings = &resolved.settings;
    let driver = Driver::choose(settings, &driver::gpus());
    let steps: Vec<Step> = if args.steps.is_empty() {
        used(settings, &driver)
    } else {
        [Step::Mesa, Step::Fsr4]
            .into_iter()
            .filter(|step| args.steps.contains(step))
            .collect()
    };
    let chosen = format!("{}: {}", pengvin_core::config::name(&driver.family), driver.reason);
    if steps.is_empty() {
        println!("nothing to set up for the driver chosen ({chosen}); name mesa or fsr4 to have them anyway");
        return Ok(());
    }
    if args.dry_run {
        let mesa = mesa::Mesa::of(settings);
        let fsr4 = fsr4::Fsr4::of(settings);
        println!("deps     {}", settings.paths.deps);
        println!("driver   {chosen}");
        for step in steps {
            let (name, plan) = match step {
                Step::Mesa => ("mesa", mesa.plan()?),
                Step::Fsr4 => ("fsr4", fsr4.plan()),
            };
            println!("{name:<8} {}", plan.replace('\n', "\n         "));
        }
        return Ok(());
    }
    install(&resolved, &steps, "pengvin setup", reporter)
}

pub fn install(resolved: &Resolved, steps: &[Step], command: &str, reporter: &Reporter) -> Result<(), Failure> {
    let settings = &resolved.settings;
    let deps = &settings.paths.deps;
    if unsafe { libc::geteuid() } == 0 && std::env::var_os("SUDO_UID").is_some() {
        return Err(Failure::Config(format!(
            "setup under sudo would leave {deps} owned by root: run it as yourself"
        )));
    }
    std::fs::create_dir_all(deps).at(deps)?;
    let holder = Holder {
        pid: std::process::id(),
        command: command.to_owned(),
        profile: resolved.profile.clone(),
        started: clock::iso(clock::now()),
    };
    let _lock = lock::acquire(&deps.join("setup.lock"), &holder, "setup")?;
    for step in steps {
        match step {
            Step::Mesa => mesa::Mesa::of(settings).run(reporter)?,
            Step::Fsr4 => fsr4::Fsr4::of(settings).run(reporter)?,
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Current,
    Stale,
    Missing,
    Unused,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub step: Step,
    pub state: State,
    pub place: PathBuf,
}

pub fn status(settings: &Settings, driver: &Driver) -> [Status; 2] {
    let mesa = mesa::Mesa::of(settings);
    let fsr4 = fsr4::Fsr4::of(settings);
    let ours = driver.icd.as_deref() == Some(settings.paths.radv_icd().as_path());
    let radv = match mesa.installed() {
        mesa::Installed::Current => State::Current,
        mesa::Installed::Stale => State::Stale,
        mesa::Installed::Missing if ours => State::Missing,
        mesa::Installed::Missing => State::Unused,
    };
    let wanted = settings.display.fsr4.preset().is_some() || settings.display.frame_generation;
    let upscaler = match fsr4.installed() {
        true => State::Current,
        false if wanted => State::Missing,
        false => State::Unused,
    };
    [
        Status { step: Step::Mesa, state: radv, place: mesa.place().to_path_buf() },
        Status { step: Step::Fsr4, state: upscaler, place: fsr4.place().to_path_buf() },
    ]
}

pub fn run(args: Args) -> ExitCode {
    match setup(&args, &Reporter::new(false)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("pengvin: {failure}");
            ExitCode::from(failure.code())
        }
    }
}
