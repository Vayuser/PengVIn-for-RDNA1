
use super::target::{RayNodes, Target};
use super::{RayWalk, SpirvError, program_id, rayquery_walks};
use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lift {
    RayQuery,
    TitleWalk(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub at: usize,
    pub bvh64: bool,
    pub span: Option<(usize, usize)>,
    pub lift: Lift,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramCensus {
    pub id: u32,
    pub wave64: bool,
    pub sites: Vec<Site>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Whole,
    Partly,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Unit {
    Loop(usize, usize),
    Alone(usize),
}

impl ProgramCensus {
    fn unit(&self, site: &Site) -> Unit {
        let Some((head, end)) = site.span else {
            return Unit::Alone(site.at);
        };
        let (h, e) = self
            .sites
            .iter()
            .filter_map(|s| s.span)
            .filter(|&(h, e)| h <= head && end <= e)
            .max_by_key(|&(h, e)| (e - h, std::cmp::Reverse(h)))
            .unwrap_or((head, end));
        Unit::Loop(h, e)
    }

    pub fn loops(&self) -> usize {
        self.sites
            .iter()
            .map(|s| self.unit(s))
            .collect::<BTreeSet<_>>()
            .len()
    }

    pub fn lifted_loops(&self) -> usize {
        let all: BTreeSet<Unit> = self.sites.iter().map(|s| self.unit(s)).collect();
        let kept: BTreeSet<Unit> = self
            .sites
            .iter()
            .filter(|s| s.lift != Lift::RayQuery)
            .map(|s| self.unit(s))
            .collect();
        all.difference(&kept).count()
    }

    pub fn verdict(&self) -> Verdict {
        let lifted = self
            .sites
            .iter()
            .filter(|s| s.lift == Lift::RayQuery)
            .count();
        if lifted == self.sites.len() {
            Verdict::Whole
        } else if lifted == 0 {
            Verdict::None
        } else {
            Verdict::Partly
        }
    }

    pub fn rows(&self) -> String {
        let mut out = String::new();
        for s in &self.sites {
            let span = s
                .span
                .map_or_else(|| "-".to_string(), |(a, b)| format!("{a:#06x}..{b:#06x}"));
            let walk = match self.unit(s) {
                Unit::Loop(a, b) => format!("{a:#06x}..{b:#06x}"),
                Unit::Alone(_) => "-".to_string(),
            };
            let (lift, why) = match &s.lift {
                Lift::RayQuery => ("ray-query", ""),
                Lift::TitleWalk(why) => ("title-walk", why.as_str()),
            };
            out += &format!(
                "{:08x}\twave{}\t{:#06x}\t{}\t{span}\t{walk}\t{lift}\t{why}\n",
                self.id,
                if self.wave64 { 64 } else { 32 },
                s.at,
                if s.bvh64 { "bvh64" } else { "bvh" },
            );
        }
        out
    }
}

pub fn rt_census(
    code: &[u8],
    wave64: bool,
    target: &Target,
) -> Result<Option<ProgramCensus>, SpirvError> {
    let walks = rayquery_walks(code, wave64)?;
    if walks.is_empty() {
        return Ok(None);
    }
    let sites = walks
        .iter()
        .zip(lifts(code, wave64, &walks, target)?)
        .map(|(w, lift)| Site {
            at: w.at,
            bvh64: w.bvh64,
            span: w.span,
            lift,
        })
        .collect();
    Ok(Some(ProgramCensus {
        id: program_id(code),
        wave64,
        sites,
    }))
}

fn lifts(
    code: &[u8],
    wave64: bool,
    walks: &[RayWalk],
    target: &Target,
) -> Result<Vec<Lift>, SpirvError> {
    if target.ray_nodes == RayNodes::Structures && target.unported().is_none() {
        let cfg = super::cfg::Cfg::build(code, wave64, 0)?;
        let plan = super::rayquery::analyze(&cfg, wave64);
        let lifted = plan.lifted_bvh_offsets(&cfg);
        return Ok(walks
            .iter()
            .map(|w| {
                if lifted.contains(&w.at) {
                    Lift::RayQuery
                } else {
                    Lift::TitleWalk("unlifted by rayquery lifter".to_string())
                }
            })
            .collect());
    }
    let why = match target.ray_nodes {
        RayNodes::Native => {
            "no lifter: ray nodes native, the card intersects the title's walk".to_string()
        }
        RayNodes::Lowered | RayNodes::Structures => {
            format!(
                "no lifter: {}",
                target.unported().unwrap_or("ray nodes not native")
            )
        }
    };
    Ok(walks.iter().map(|_| Lift::TitleWalk(why.clone())).collect())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Totals {
    pub programs: usize,
    pub bvh64_only: usize,
    pub bvh_only: usize,
    pub both: usize,
    pub sites: usize,
    pub lifted_sites: usize,
    pub loops: usize,
    pub lifted_loops: usize,
    pub whole: usize,
    pub partly: usize,
    pub none: usize,
}

impl Totals {
    pub fn add(&mut self, p: &ProgramCensus) {
        let b64 = p.sites.iter().any(|s| s.bvh64);
        let b32 = p.sites.iter().any(|s| !s.bvh64);
        self.programs += 1;
        match (b64, b32) {
            (true, true) => self.both += 1,
            (true, false) => self.bvh64_only += 1,
            (false, _) => self.bvh_only += 1,
        }
        self.sites += p.sites.len();
        self.lifted_sites += p.sites.iter().filter(|s| s.lift == Lift::RayQuery).count();
        self.loops += p.loops();
        self.lifted_loops += p.lifted_loops();
        match p.verdict() {
            Verdict::Whole => self.whole += 1,
            Verdict::Partly => self.partly += 1,
            Verdict::None => self.none += 1,
        }
    }
}

impl fmt::Display for Totals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "programs {} (bvh64 {}, bvh {}, both {}); sites {} lifted {}; loops {} lifted {}; programs whole {} partly {} none {}",
            self.programs,
            self.bvh64_only,
            self.bvh_only,
            self.both,
            self.sites,
            self.lifted_sites,
            self.loops,
            self.lifted_loops,
            self.whole,
            self.partly,
            self.none
        )
    }
}
