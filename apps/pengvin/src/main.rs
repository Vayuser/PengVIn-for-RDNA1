mod arena;
mod benchmark;
mod census;
mod frame_trace;
mod gui;
mod heat_haze;
mod input;
mod inspect;
mod light;
mod install;
mod mips;
mod pengvin_menu;
mod profiling;
mod revision;
mod run;
mod settings;
mod setup;
mod shaders;
mod slot2;
mod stream_pager;
mod title;
mod vignette;

use std::os::fd::RawFd;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "pengvin",
    version,
    about = "Run an Xbox Series title natively on Linux"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the title: shaders first, then the title, with its log and run record kept.
    #[command(after_help = "\
Settings come from ~/.config/PengVIn/config.toml, then its [profile.NAME], then the flags.
Exit codes: the title's own; 2 config, 10 a tool failed, 11 driver, 13 game files, 14 another run holds the lock, 15 the bench's route did not finish, 130 interrupted.")]
    Run(run::Args),
    /// Run the scripted benchmark and export its evidence.
    Benchmark(benchmark::cli::Cli),
    #[command(about = "Install the graphics driver, upscalers and frame generation.", after_help = "\
Exit codes: 2 config, 10 a tool failed, 12 something to install first, 14 another setup holds the lock, 20 fetch, 30 the Mesa checkout, 40 build.")]
    Setup(setup::Args),
    /// Open the launcher: play, the settings of each profile, the logs, setup and updates in a window.
    Gui(gui::Args),
    /// Make this build the installed one: a copy under ~/.local/share/PengVIn/versions, the
    /// `current` link to it, and the application shortcut that starts `pengvin gui` from there.
    Install,
    #[command(about = "Build and install the latest signed source from Radicle.")]
    #[command(after_help = "\
Exit codes: 10 a tool failed, 12 missing requirement, 14 another update holds the lock, 20 fetch, 30 the source checkout, 40 build.")]
    Update,
    /// What a run recorded with --profiling: with no command, the recordings there are.
    Profiling(profiling::Cli),
    #[command(about = "Read a .pvlight capture, or list local captures.")]
    Light(light::Cli),
    /// Compile shaders without running the title, or look into them.
    Shaders {
        #[command(flatten)]
        config: run::Config,
        #[command(subcommand)]
        command: ShadersCommand,
    },
    /// Map and bind a title executable without running it.
    Bind {
        #[command(flatten)]
        config: run::Config,
        /// The config's game executable when left out.
        exe: Option<PathBuf>,
        /// List every import with who answers it: `hle`, `title`, the `pengvin-win32` slice and module, or `missing`.
        #[arg(long)]
        imports: bool,
    },
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths (the config's game when
    /// none is given) and show which ones our runtime covers.
    Census {
        #[command(flatten)]
        config: run::Config,
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
        /// Write one row per `dll!function` (class, `no-wine` slice, images using it) to this file.
        #[arg(long)]
        tsv: Option<PathBuf>,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// List the pads the runtime sees: evdev node, kind, bus, rumble, and the hidraw node that
    /// takes triggers and light bar (and whether this user may write it). Changes nothing.
    Input,
    #[command(hide = true)]
    Ask(gui::ask::Args),
    #[command(hide = true)]
    Title {
        #[arg(long)]
        handoff_fd: RawFd,
        #[arg(long)]
        channel_fd: RawFd,
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    #[command(hide = true)]
    Step {
        #[arg(long)]
        handoff_fd: RawFd,
        #[arg(long)]
        channel_fd: RawFd,
    },
    #[command(hide = true)]
    Rest {
        #[arg(long)]
        handoff_fd: RawFd,
        #[arg(long)]
        channel_fd: RawFd,
    },
}

#[derive(Subcommand)]
enum ShadersCommand {
    /// Compile every shader the title ships, as the run does once the title closes.
    Compile {
        /// Only the ones the title has used, as the run does before the title starts.
        #[arg(long)]
        first_uses: bool,
    },
    /// One compute pipeline of shaders.rpf and nothing beside it, with the step's memory
    /// before our translation, after it and after the driver's pipeline creation.
    Alone {
        /// compute:INDEX[:counted|:guess=G]
        which: String,
        /// Keep the module given to the driver in this file.
        #[arg(long)]
        spirv: Option<PathBuf>,
    },
    /// Every program of shaders.rpf, largest estimate first, as a TSV.
    Rank {
        /// Translate every compute program for this target too: native or nvidia.
        #[arg(long)]
        translate: Option<String>,
    },
    /// The near-identical compute programs a compile builds as one, translated for a target
    /// (native or nvidia) alone and merged, as a TSV: indices, their words, the merged words.
    Merges {
        #[arg(long, default_value = "nvidia")]
        translate: String,
    },
}

fn maps_the_title() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|command| command == "title" || command == "bind")
}

// A10: mimalloc as the Rust global allocator. The allocator choice and the
// release profile's fat LTO are compile-time only -- there is no runtime
// kill-switch back to the system allocator or thin LTO (rebuild to revert;
// the `diag` profile is the fast-iteration escape). Only the tuning defaults
// in tune_allocator() can be overridden at runtime via MIMALLOC_* env vars
// (MIMALLOC_PURGE_DELAY, MIMALLOC_PAGE_COMMIT_ON_DEMAND).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn tune_allocator() {
    unsafe extern "C" {
        fn mi_option_set_default(option: std::ffi::c_int, value: std::ffi::c_long);
    }
    // SAFETY: option ids for libmimalloc-sys 0.1.49 v3 (no `v2` feature):
    // mi_option_purge_delay = 15, mi_option_page_commit_on_demand = 40.
    // set_default loses to MIMALLOC_* env vars when they are set.
    unsafe {
        mi_option_set_default(15, 200);
        mi_option_set_default(40, 1);
    }
}

fn main() -> ExitCode {
    tune_allocator();
    let window = maps_the_title().then(|| pengvin_linux::mem::hold(pengvin_linux::mem::SPACE));
    pengvin_core::logging::init();
    if let Some(Err(why)) = window {
        tracing::error!("{why}");
        eprintln!(
            "pengvin: the title's address space could not be held in this process; not running with memory the card driver could map over"
        );
        return ExitCode::FAILURE;
    }
    match dispatch(Cli::parse().command) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("pengvin: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn resolved(config: &run::Config) -> Result<settings::Resolved> {
    config
        .asked(None, None)
        .and_then(|asked| asked.resolve())
        .map_err(|failure| anyhow::anyhow!("{failure}"))
}

fn game(resolved: &settings::Resolved) -> Result<run::plan::GameDir> {
    run::plan::GameDir::check(&resolved.settings, &resolved.file).map_err(|failure| anyhow::anyhow!("{failure}"))
}

static CHANNEL: std::sync::OnceLock<run::channel::Channel> = std::sync::OnceLock::new();

fn device_lost(why: &str) {
    if let Some(channel) = CHANNEL.get() {
        channel.send(&run::channel::Message::DeviceLost { why: why.to_owned() });
    }
}

fn route_ended(end: &pengvin_loader::route::End) {
    use pengvin_loader::route::End;
    if let Some(channel) = CHANNEL.get() {
        channel.send(&match end {
            End::Done => run::channel::Message::RouteDone,
            End::Lost(why) => run::channel::Message::RouteLost { why: why.clone() },
        });
    }
    if settings::get().dev.script.exit_at_end {
        pengvin_win32::psm::end_title("the route ended");
    }
}

fn installed(done: Result<(), run::failure::Failure>) -> ExitCode {
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("pengvin: {failure}");
            ExitCode::from(failure.code())
        }
    }
}

fn dispatch(command: Command) -> Result<ExitCode> {
    match command {
        Command::Run(args) => return Ok(run::run(args)),
        Command::Benchmark(cli) => return benchmark::cli::run(cli),
        Command::Setup(args) => return Ok(setup::run(args)),
        Command::Gui(args) => return Ok(gui::run(args)),
        Command::Ask(args) => return Ok(gui::ask::run(&args)),
        Command::Install => return Ok(installed(install::install().map(|installed| {
            println!("installed commit {} as {}", installed.commit, install::current().join("pengvin").display());
        }))),
        Command::Update => {
            let updated = gui::preferences::Preferences::load()
                .and_then(|prefs| install::update(&run::Reporter::new(false), prefs.update_channel()))
                .map(|updated| match updated {
                    install::Updated::To(commit) => println!("update: commit {commit} is installed"),
                    install::Updated::Already(commit) => println!("update: commit {commit} is the newest, and it is installed"),
                });
            return Ok(installed(updated));
        }
        Command::Profiling(cli) => return profiling::run(cli),
        Command::Light(cli) => light::read(cli)?,
        Command::Shaders { config, command } => {
            let command = match command {
                ShadersCommand::Compile { first_uses } => run::Shaders::Compile { first_uses },
                ShadersCommand::Alone { which, spirv } => run::Shaders::Alone { which, spirv },
                ShadersCommand::Rank { translate } => {
                    let resolved = resolved(&config)?;
                    let game = game(&resolved)?;
                    settings::install(&resolved.settings);
                    shaders::rank(game.path(), translate.as_deref())?;
                    return Ok(ExitCode::SUCCESS);
                }
                ShadersCommand::Merges { translate } => {
                    let resolved = resolved(&config)?;
                    let game = game(&resolved)?;
                    settings::install(&resolved.settings);
                    for line in pengvin_gpu::d3d12x::precompile::merges(game.path(), &translate, |n| eprintln!("{n}")).map_err(|why| anyhow::anyhow!(why))? {
                        println!("{line}");
                    }
                    return Ok(ExitCode::SUCCESS);
                }
            };
            return Ok(run::shaders(&config, command));
        }
        Command::Bind { config, exe, imports } => {
            let resolved = resolved(&config)?;
            let exe = match exe {
                Some(exe) => exe,
                None => game(&resolved)?.exe(),
            };
            settings::install(&resolved.settings);
            title::run(&exe, title::Mode::Bind { imports })?;
        }
        Command::Inspect { file, imports, exports } => inspect::run(&file, imports, exports)?,
        Command::Census { config, paths, strict, missing, tsv } => {
            let paths = if paths.is_empty() {
                vec![game(&resolved(&config)?)?.path().to_path_buf()]
            } else {
                paths
            };
            census::run(paths, strict, missing, tsv)?;
        }
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list)?,
        Command::Input => input::run()?,
        Command::Title { handoff_fd, channel_fd, title_args } => {
            let handoff: run::TitleHandoff = run::channel::handoff(handoff_fd).map_err(anyhow::Error::msg)?;
            let _ = CHANNEL.set(run::channel::Channel::adopt(channel_fd));
            pengvin_gpu::d3d12x::on_device_lost(device_lost);
            pengvin_loader::route::on_end(route_ended);
            settings::install(&handoff.settings);
            settings::install_written(handoff.written.clone());
            let play = handoff.benchmark.as_ref().is_none_or(|bench| bench.interactive);
            if let Some(benchmark) = handoff.benchmark {
                let installed = run::channel::install_benchmark(
                    benchmark.origin_ns,
                    benchmark.ack_fd,
                    benchmark.presentation,
                    benchmark.interactive,
                    CHANNEL.get().expect("title channel"),
                );
                if let Err(error) = installed {
                    if !benchmark.interactive {
                        return Err(error);
                    }
                    tracing::warn!(%error, "in-game benchmarking unavailable");
                }
            }
            if let Some(fd) = handoff.probes {
                profiling::attach(fd)?;
            }
            pengvin_hle::runtime::set_title_args(title_args);
            if let Some(path) = &handoff.settings.dev.threads_log {
                pengvin_linux::thread::log_to(path);
            }
            pengvin_gpu::splash::set_commit(revision::SHORT.to_owned());
            title::run(&handoff.exe, title::Mode::Execute { auto_pager: handoff.auto_pager, play })?;
        }
        Command::Step { handoff_fd, channel_fd } => {
            let handoff: run::precompile::StepHandoff = run::channel::handoff(handoff_fd).map_err(anyhow::Error::msg)?;
            let channel = run::channel::Channel::adopt(channel_fd);
            settings::install(&handoff.settings);
            pengvin_linux::net::isolate_loopback_only().map_err(anyhow::Error::msg)?;
            return Ok(shaders::step(handoff, &channel));
        }
        Command::Rest { handoff_fd, channel_fd } => return Ok(run::rest(handoff_fd, channel_fd)),
    }
    Ok(ExitCode::SUCCESS)
}
