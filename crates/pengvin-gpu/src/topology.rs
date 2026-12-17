use std::fmt;
use std::sync::OnceLock;

use pengvin_linux::cpu::{self, CpuSet, Placement, Why};
use pengvin_linux::thread::Class;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Affinity {
    #[default]
    Split,
    Ccd,
    Title,
    All,
}

pengvin_core::choices!(Affinity {
    Affinity::Split => "Split",
    Affinity::Ccd => "CCD",
    Affinity::Title => "Title affinity",
    Affinity::All => "All cores",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub affinity: Affinity,
    pub why: Why,
    pub sim: Option<CpuSet>,
    pub render: Option<CpuSet>,
    pub feed: Option<CpuSet>,
    pub workers: Option<CpuSet>,
}

impl Plan {
    pub fn from(affinity: Affinity, placement: &Placement) -> Plan {
        let sides = matches!(placement.why, Why::Domains { .. } | Why::Domain(_));
        let sim = sides.then_some(placement.sim);
        let workers = placement.partitioned().then_some(placement.workers);
        let apart = matches!(placement.why, Why::Domains { .. });
        let (sim, render, feed, workers) = match affinity {
            Affinity::Split => {
                let render = sides.then_some(placement.render);
                (sim, render, if apart { render } else { workers }, workers)
            }
            Affinity::Ccd => (sim, sim, workers, workers),
            Affinity::Title | Affinity::All => (None, None, None, None),
        };
        Plan {
            affinity,
            why: placement.why,
            sim,
            render,
            feed,
            workers,
        }
    }

    pub fn ours(&self, class: Option<Class>) -> Option<CpuSet> {
        match class {
            Some(Class::Present) => self.feed,
            _ => self.workers,
        }
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cpus = |set: Option<CpuSet>| set.map_or_else(|| "unpinned".to_string(), |set| set.to_string());
        write!(
            f,
            "{:?} ({:?}): the title's simulation {}, its render workers {}, our feed {}, our workers {}",
            self.affinity,
            self.why,
            cpus(self.sim),
            cpus(self.render),
            cpus(self.feed),
            cpus(self.workers),
        )
    }
}

pub fn plan() -> &'static Plan {
    static PLAN: OnceLock<Plan> = OnceLock::new();
    PLAN.get_or_init(|| Plan::from(crate::settings::settings().affinity, &cpu::host().1))
}

pub fn worker_cpus() -> Option<CpuSet> {
    plan().workers
}

pub fn pin_background_worker() {
    let Some(cpus) = plan().ours(pengvin_linux::thread::current_class()) else {
        return;
    };
    if let Err(e) = cpu::pin_current(&cpus) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = %e, %cpus, "a thread of ours could not be pinned to its CPUs"));
    }
}
