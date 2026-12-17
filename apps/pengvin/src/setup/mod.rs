pub mod mesa;
mod nvidia;
mod sdk;
pub mod tool;

use pengvin_loader::resolution::Upscaler;
use sdk::Sdk;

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
    Dlss,
    Dlssg,
    Xess,
    Xefg,
}

impl Step {
    const ALL: [Self; 6] = [Self::Mesa, Self::Fsr4, Self::Dlss, Self::Dlssg, Self::Xess, Self::Xefg];

    pub fn name(self) -> &'static str {
        match self {
            Self::Mesa => "mesa",
            Self::Fsr4 => "fsr4",
            Self::Dlss => "dlss",
            Self::Dlssg => "dlssg",
            Self::Xess => "xess",
            Self::Xefg => "xefg",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Mesa => "Patched RADV",
            Self::Fsr4 => "AMD FSR",
            Self::Dlss => "DLSS Preset M",
            Self::Dlssg => "DLSS Frame Generation",
            Self::Xess => "Intel XeSS",
            Self::Xefg => "Intel XeFG",
        }
    }

    fn wanted(self, settings: &Settings) -> bool {
        let display = &settings.display;
        let upscaler = display.selected_upscaler();
        match self {
            Self::Mesa => false,
            Self::Fsr4 => {
                display.frame_generation
                    || (display.fidelityfx().preset().is_some()
                        && (upscaler != Upscaler::Xess || settings.live_upscaling()))
            }
            Self::Dlss => upscaler == Upscaler::Dlss,
            Self::Xefg => display.xefg,
            Self::Xess => upscaler == Upscaler::Xess,
            Self::Dlssg => display.dlss_frame_generation != pengvin_gpu::vk::dlssg::Mode::Off,
        }
    }

    pub fn installed(self, settings: &Settings) -> bool {
        match self {
            Self::Mesa => matches!(mesa::Mesa::of(settings).installed(), mesa::Installed::Current),
            Self::Fsr4 => Sdk::fsr4(settings).installed(),
            Self::Xess => Sdk::xess(settings).installed(),
            Self::Xefg => Sdk::xefg(settings).installed(),
            Self::Dlss => nvidia::dlss_ready(&settings.paths.dlss()),
            Self::Dlssg => nvidia::dlssg_ready(&settings.paths.dlssg()),
        }
    }
}

pub fn dlssg_cache(settings: &Settings) -> PathBuf {
    nvidia::cache(&settings.paths.dlssg())
}

pub fn pending(settings: &Settings) -> Vec<Step> {
    Step::ALL
        .into_iter()
        .filter(|s| s.wanted(settings) && !s.installed(settings))
        .collect()
}

fn expanded(settings: &Settings, steps: &[Step]) -> Vec<Step> {
    let fsr = steps.contains(&Step::Dlss)
        || (steps.contains(&Step::Xess) && (settings.title.menu || settings.display.frame_generation));
    Step::ALL
        .into_iter()
        .filter(|s| steps.contains(s) || (*s == Step::Fsr4 && fsr))
        .collect()
}

#[derive(clap::Args)]
pub struct Args {
    #[command(flatten)]
    layers: crate::run::Layers,
    #[arg(
        value_enum,
        value_name = "STEP",
        help = "Defaults to the driver and graphics settings for this profile."
    )]
    steps: Vec<Step>,
    /// Show what each step would do, and change nothing.
    #[arg(long)]
    dry_run: bool,
}

fn used(settings: &Settings, driver: &Driver) -> Vec<Step> {
    let ours = driver.icd.as_deref() == Some(settings.paths.radv_icd().as_path());
    Step::ALL
        .into_iter()
        .filter(|s| {
            s.wanted(settings)
                || match s {
                    Step::Mesa => ours,
                    Step::Fsr4 => driver.family == Family::Radv,
                    _ => false,
                }
        })
        .collect()
}

fn setup(args: &Args, reporter: &Reporter) -> Result<(), Failure> {
    let resolved = args.layers.asked(Vec::new())?.resolve()?;
    let settings = &resolved.settings;
    let driver = Driver::choose(settings, &driver::gpus());
    let steps = if args.steps.is_empty() {
        used(settings, &driver)
    } else {
        args.steps.clone()
    };
    let chosen = format!("{}: {}", pengvin_core::config::name(&driver.family), driver.reason);
    if steps.is_empty() {
        println!("nothing to set up for the driver chosen ({chosen})");
        return Ok(());
    }
    if args.dry_run {
        let mesa = mesa::Mesa::of(settings);
        println!("deps     {}", settings.paths.deps);
        println!("driver   {chosen}");
        for step in expanded(settings, &steps) {
            let plan = match step {
                Step::Mesa => mesa.plan()?,
                Step::Fsr4 => Sdk::fsr4(settings).plan(),
                Step::Xess => Sdk::xess(settings).plan(),
                Step::Xefg => Sdk::xefg(settings).plan(),
                _ if step.installed(settings) => "current".into(),
                Step::Dlss => format!(
                    "would build d4r and prepare Preset M in {}",
                    settings.paths.dlss().display()
                ),
                Step::Dlssg => format!(
                    "would fetch DLSS-G and build nvxrt and its kernel cache in {}",
                    settings.paths.dlssg().display()
                ),
            };
            println!("{:<8} {}", step.name(), plan.replace('\n', "\n         "));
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
    for step in expanded(settings, steps) {
        if crate::run::child::stopped() {
            return Err(Failure::Tool("Installation cancelled".into()));
        }
        match step {
            Step::Mesa => mesa::Mesa::of(settings).run(reporter)?,
            Step::Fsr4 => Sdk::fsr4(settings).run(reporter)?,
            Step::Xess => Sdk::xess(settings).run(reporter)?,
            Step::Xefg => Sdk::xefg(settings).run(reporter)?,
            Step::Dlss => nvidia::dlss(&settings.paths.dlss(), reporter)?,
            Step::Dlssg => nvidia::dlssg(&settings.paths.dlssg(), reporter)?,
        }
        if step != Step::Mesa && !step.installed(settings) {
            return Err(Failure::Build(format!("{} verification failed", step.title())));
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

pub fn status(settings: &Settings, driver: &Driver) -> [Status; 6] {
    let mesa = mesa::Mesa::of(settings);
    let ours = driver.icd.as_deref() == Some(settings.paths.radv_icd().as_path());
    let radv = match mesa.installed() {
        mesa::Installed::Current => State::Current,
        mesa::Installed::Stale => State::Stale,
        mesa::Installed::Missing if ours => State::Missing,
        mesa::Installed::Missing => State::Unused,
    };
    let graphics = |step: Step, place| {
        let state = if step.installed(settings) {
            State::Current
        } else if step.wanted(settings) {
            State::Missing
        } else {
            State::Unused
        };
        Status { step, state, place }
    };
    [
        Status {
            step: Step::Mesa,
            state: radv,
            place: mesa.place().to_path_buf(),
        },
        graphics(Step::Fsr4, settings.paths.fsr4()),
        graphics(Step::Dlss, settings.paths.dlss()),
        graphics(Step::Dlssg, settings.paths.dlssg()),
        graphics(Step::Xess, settings.paths.xess()),
        graphics(Step::Xefg, settings.paths.xefg()),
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
