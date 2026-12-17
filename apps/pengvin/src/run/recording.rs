use super::plan::Plan;

#[cfg(not(feature = "profiling"))]
pub use off::Recording;
#[cfg(feature = "profiling")]
pub use on::Recording;

pub fn notes(plan: &Plan) -> impl Iterator<Item = String> {
    let settings = &plan.settings;
    let mismatch = if plan.driver.icd.as_deref() == Some(settings.paths.radv_icd().as_path()) {
        crate::setup::mesa::probe_mismatch(settings)
    } else {
        None
    };
    let sampled = match settings.profiling.sample_hz.get() {
        0 => "no samples".to_owned(),
        hz => format!("{hz} samples a second of each thread"),
    };
    let note = format!(
        "profiling: the run is recorded to {}, with {sampled}",
        settings.paths.logs.join("RUN.pvprof").display()
    );
    std::iter::once(note).chain(mismatch)
}

#[cfg(feature = "profiling")]
mod on {
    use std::os::fd::RawFd;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use pengvin_profile::names::{self, Names};
    use pengvin_profile::record::{Knobs, Recorder};

    use crate::run::plan::Plan;
    use crate::run::record;
    use crate::run::report::{Outcome, Reporter};

    pub struct Recording(Option<Mutex<Recorder>>, Option<std::thread::JoinHandle<Vec<(u64, String)>>>);

    fn names(plan: &Plan) -> Option<std::thread::JoinHandle<Vec<(u64, String)>>> {
        let game = plan.game.path().to_path_buf();
        std::thread::Builder::new()
            .name("pengvin-program-names".to_owned())
            .spawn(move || pengvin_gpu::program_names(&game).unwrap_or_default())
            .ok()
    }

    fn machine(plan: &Plan) -> Vec<(String, String)> {
        let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
        let field = |text: &str, key: &str| text.lines().find(|line| line.starts_with(key)).and_then(|line| line.split_once(':')).map(|(_, value)| value.trim().to_owned());
        let chosen = |text: &str| text.split_once('[').and_then(|(_, rest)| rest.split_once(']')).map_or_else(|| text.trim().to_owned(), |(chosen, _)| chosen.to_owned());
        let cpuinfo = read("/proc/cpuinfo");
        let threads = cpuinfo.lines().filter(|line| line.starts_with("processor")).count();
        let memory = field(&read("/proc/meminfo"), "MemTotal").and_then(|kb| kb.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0);
        let cards: Vec<String> = plan.gpus.iter().map(|gpu| format!("{:04x}:{}{}", gpu.vendor, gpu.device.trim_start_matches("0x"), if gpu.boot { " (boot)" } else { "" })).collect();
        [
            ("machine.cpu", field(&cpuinfo, "model name").unwrap_or_default()),
            ("machine.threads", threads.to_string()),
            ("machine.memory_mb", (memory >> 10).to_string()),
            ("machine.kernel", read("/proc/sys/kernel/osrelease").trim().to_owned()),
            ("machine.huge_pages", chosen(&read("/sys/kernel/mm/transparent_hugepage/enabled"))),
            ("machine.governor", read("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor").trim().to_owned()),
            ("machine.cards", cards.join(", ")),
        ]
        .map(|(key, value)| (key.to_owned(), value))
        .into()
    }

    fn begin(plan: &Plan, path: &Path, run: &str, profile: Option<&str>) -> Result<Recorder, String> {
        let build = plan.game.build_hash().map_err(|error| format!("{}: {error}", plan.game.exe().display()))?;
        let seeds = pengvin_game::hooks::names(&build);
        let file = names::file(&pengvin_core::paths::config_home(), &build);
        let settings = &plan.settings.profiling;
        let machine = machine(plan);
        let meta = [
            ("run", run.to_owned()),
            ("profile", profile.unwrap_or("default").to_owned()),
            ("commit", crate::revision::SHORT.to_owned()),
            ("exe", plan.exe.to_string_lossy().into_owned()),
            ("game", plan.game.path().to_string_lossy().into_owned()),
            ("build", build),
            ("names", file.to_string_lossy().into_owned()),
            ("expand", settings.expand.join(" ")),
            ("gpu", pengvin_core::config::name(&settings.gpu)),
            ("settings", serde_json::to_string(&plan.settings).unwrap_or_default()),
            ("driver", format!("{:?}{}", plan.driver.family, plan.driver.icd.as_ref().map(|icd| format!(" {}", icd.display())).unwrap_or_default())),
        ]
        .map(|(key, value)| (key.to_owned(), value))
        .into_iter()
        .chain(machine)
        .collect::<Vec<_>>();
        let knobs = Knobs {
            bare_every: settings.bare_every,
            sample_hz: settings.sample_hz.get(),
            stack_bytes: settings.stack_bytes.get(),
            ops: settings.ops,
            gpus: plan.gpus.iter().map(|gpu| gpu.sysfs.clone()).collect(),
            names: Names::load(&file, &seeds),
        };
        Recorder::start(path, &meta, knobs)
    }

    impl Recording {
        pub fn start(plan: &Plan, path: &Path, run: &str, profile: Option<&str>, wanted: bool, reporter: &Reporter) -> Self {
            if !wanted {
                return Self(None, None);
            }
            match begin(plan, path, run, profile) {
                Ok(recorder) => Self(Some(Mutex::new(recorder)), names(plan)),
                Err(why) => {
                    reporter.note(&format!("profiling: not recording: {why}"));
                    Self(None, None)
                }
            }
        }

        pub fn probes(&self) -> Option<RawFd> {
            self.0.as_ref().map(|recorder| recorder.lock().unwrap_or_else(|e| e.into_inner()).fd())
        }

        pub fn watch(&self, pid: i32) {
            if let Some(recorder) = &self.0 {
                recorder.lock().unwrap_or_else(|e| e.into_inner()).watch(pid);
            }
        }

        pub fn finish(self, code: i32, outcome: Outcome, reporter: &Reporter) -> Option<PathBuf> {
            let recorder = self.0?.into_inner().unwrap_or_else(|e| e.into_inner());
            if let Some(names) = self.1.and_then(|thread| thread.join().ok()) {
                recorder.program_names(&names);
            }
            let facts = [
                ("exit_code".to_owned(), code.to_string()),
                ("outcome".to_owned(), pengvin_core::config::name(&outcome)),
            ];
            match recorder.finish(&facts) {
                Ok(done) => {
                    record::link(&done.path, "last.pvprof");
                    if done.frames > 0 && !done.gpu_stamps {
                        reporter.note("profiling: no GPU command timestamps recorded. check the driver and probe setup in the run log");
                    }
                    let sampler = match done.sampler.as_str() {
                        "user and kernel, counters" => String::new(),
                        other => format!("; sampler {other}"),
                    };
                    let lost = if done.lost + done.lost_perf + done.lost_switches > 0 {
                        format!(", lost {} events / {} perf records / {} switches", done.lost, done.lost_perf, done.lost_switches)
                    } else {
                        String::new()
                    };
                    reporter.note(&format!(
                        "profiling: {} ({:.1} MB, {} frames, {} events{lost}, {} samples{sampler}); read it with pengvin profiling show",
                        done.path.display(),
                        done.bytes as f64 / 1_048_576.0,
                        done.frames,
                        done.events,
                        done.samples,
                    ));
                    Some(done.path)
                }
                Err(why) => {
                    reporter.note(&format!("profiling: the recording was not finished: {why}"));
                    None
                }
            }
        }
    }
}

#[cfg(not(feature = "profiling"))]
mod off {
    use std::os::fd::RawFd;
    use std::path::{Path, PathBuf};

    use crate::run::plan::Plan;
    use crate::run::report::{Outcome, Reporter};

    pub struct Recording;

    impl Recording {
        pub fn start(_: &Plan, _: &Path, _: &str, _: Option<&str>, _: bool, _: &Reporter) -> Self {
            Self
        }

        pub fn probes(&self) -> Option<RawFd> {
            None
        }

        pub fn watch(&self, _: i32) {}

        pub fn finish(self, _: i32, _: Outcome, _: &Reporter) -> Option<PathBuf> {
            None
        }
    }
}
