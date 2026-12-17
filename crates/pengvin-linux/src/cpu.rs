
use std::fmt;
use std::path::Path;

pub const MAX_CPUS: usize = 1024;
pub const MIN_TITLE_CPUS: usize = 8;
pub const MIN_WORKER_CPUS: usize = 2;
pub const IO_MAX: usize = 8;
pub const IO_MIN: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct CpuSet {
    bits: [u64; MAX_CPUS / 64],
}

impl From<crate::sys::CpuMask> for CpuSet {
    fn from(bits: crate::sys::CpuMask) -> CpuSet {
        CpuSet { bits }
    }
}

impl Default for CpuSet {
    fn default() -> CpuSet {
        CpuSet::new()
    }
}

impl CpuSet {
    pub const fn new() -> CpuSet {
        CpuSet {
            bits: [0; MAX_CPUS / 64],
        }
    }

    pub fn insert(&mut self, cpu: usize) {
        if cpu < MAX_CPUS {
            self.bits[cpu / 64] |= 1 << (cpu % 64);
        }
    }

    pub fn contains(&self, cpu: usize) -> bool {
        cpu < MAX_CPUS && self.bits[cpu / 64] >> (cpu % 64) & 1 != 0
    }

    pub fn len(&self) -> usize {
        self.bits.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|&w| w == 0)
    }

    pub fn first(&self) -> Option<usize> {
        self.iter().next()
    }

    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        (0..MAX_CPUS).filter(|&c| self.contains(c))
    }

    pub fn and(&self, other: &CpuSet) -> CpuSet {
        let mut out = *self;
        for (a, b) in out.bits.iter_mut().zip(other.bits) {
            *a &= b;
        }
        out
    }

    pub fn or(&self, other: &CpuSet) -> CpuSet {
        let mut out = *self;
        for (a, b) in out.bits.iter_mut().zip(other.bits) {
            *a |= b;
        }
        out
    }

    pub fn without(&self, other: &CpuSet) -> CpuSet {
        let mut out = *self;
        for (a, b) in out.bits.iter_mut().zip(other.bits) {
            *a &= !b;
        }
        out
    }

    pub fn parse_list(text: &str) -> Option<CpuSet> {
        let mut set = CpuSet::new();
        let text = text.trim();
        if text.is_empty() {
            return Some(set);
        }
        for part in text.split(',') {
            let (lo, hi) = match part.split_once('-') {
                Some((lo, hi)) => (
                    lo.trim().parse::<usize>().ok()?,
                    hi.trim().parse::<usize>().ok()?,
                ),
                None => {
                    let n = part.trim().parse::<usize>().ok()?;
                    (n, n)
                }
            };
            if lo > hi || hi >= MAX_CPUS {
                return None;
            }
            (lo..=hi).for_each(|c| set.insert(c));
        }
        Some(set)
    }
}

impl FromIterator<usize> for CpuSet {
    fn from_iter<I: IntoIterator<Item = usize>>(iter: I) -> CpuSet {
        let mut set = CpuSet::new();
        iter.into_iter().for_each(|c| set.insert(c));
        set
    }
}

impl fmt::Display for CpuSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        let mut cpus = self.iter().peekable();
        while let Some(lo) = cpus.next() {
            let mut hi = lo;
            while cpus.peek() == Some(&(hi + 1)) {
                hi = cpus.next().unwrap_or(hi);
            }
            if !first {
                f.write_str(",")?;
            }
            first = false;
            if lo == hi {
                write!(f, "{lo}")?;
            } else {
                write!(f, "{lo}-{hi}")?;
            }
        }
        Ok(())
    }
}

impl fmt::Debug for CpuSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CpuSet({self})")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Only,
    Performance,
    Efficiency,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    pub id: usize,
    pub siblings: CpuSet,
    pub core_id: Option<u32>,
    pub cluster_id: Option<i64>,
    pub l3: Option<usize>,
    pub kind: Kind,
    pub base_khz: Option<u64>,
    /// `acpi_cppc/highest_perf`. Kept for the log only: AMD's preferred-core ranking gives it a
    /// different value per core on parts whose cores are all alike, so it does not decide a kind.
    pub highest_perf: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct L3 {
    pub cpus: CpuSet,
    pub size: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Topology {
    pub cpus: Vec<Cpu>,
    pub l3: Vec<L3>,
}

impl Topology {
    pub fn online(&self) -> CpuSet {
        self.cpus.iter().map(|c| c.id).collect()
    }

    pub fn cores_in(&self, set: &CpuSet) -> usize {
        let mut seen: Vec<CpuSet> = Vec::new();
        for cpu in self.cpus.iter().filter(|c| set.contains(c.id)) {
            if !seen.contains(&cpu.siblings) {
                seen.push(cpu.siblings);
            }
        }
        seen.len()
    }

    fn of_kind(&self, kind: Kind) -> CpuSet {
        self.cpus
            .iter()
            .filter(|c| c.kind == kind)
            .map(|c| c.id)
            .collect()
    }
}

fn text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn number<T: std::str::FromStr>(path: &Path) -> Option<T> {
    text(path)?.trim().parse().ok()
}

fn size(text: &str) -> Option<u64> {
    let text = text.trim();
    let (digits, scale) = match text.as_bytes().last()? {
        b'K' | b'k' => (&text[..text.len() - 1], 1 << 10),
        b'M' | b'm' => (&text[..text.len() - 1], 1 << 20),
        b'G' | b'g' => (&text[..text.len() - 1], 1 << 30),
        _ => (text, 1),
    };
    digits.trim().parse::<u64>().ok().map(|n| n * scale)
}

fn online(cpu_dir: &Path) -> CpuSet {
    if let Some(set) = text(&cpu_dir.join("online")).and_then(|t| CpuSet::parse_list(&t))
        && !set.is_empty()
    {
        return set;
    }
    let Ok(entries) = std::fs::read_dir(cpu_dir) else {
        return CpuSet::new();
    };
    entries
        .filter_map(|e| {
            e.ok()?
                .file_name()
                .to_str()?
                .strip_prefix("cpu")?
                .parse()
                .ok()
        })
        .collect()
}

fn l3_of(cpu_path: &Path) -> Option<L3> {
    let entries = std::fs::read_dir(cpu_path.join("cache")).ok()?;
    let mut indices: Vec<_> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("index"))
        })
        .map(|e| e.path())
        .collect();
    indices.sort();
    indices.into_iter().find_map(|index| {
        if number::<u32>(&index.join("level"))? != 3 {
            return None;
        }
        if text(&index.join("type")).is_some_and(|t| t.trim() == "Instruction") {
            return None;
        }
        let cpus = CpuSet::parse_list(&text(&index.join("shared_cpu_list"))?)?;
        let size = text(&index.join("size"))
            .and_then(|t| size(&t))
            .unwrap_or(0);
        Some(L3 { cpus, size })
    })
}

fn kinds(root: &Path, cpus: &[Cpu]) -> Option<(CpuSet, CpuSet)> {
    let pmu = |name: &str| {
        text(&root.join("devices").join(name).join("cpus")).and_then(|t| CpuSet::parse_list(&t))
    };
    if let (Some(p), Some(e)) = (pmu("cpu_core"), pmu("cpu_atom"))
        && !p.is_empty()
        && !e.is_empty()
    {
        return Some((p, e));
    }
    let freqs: Vec<u64> = cpus.iter().map(|c| c.base_khz).collect::<Option<_>>()?;
    let lo = *freqs.iter().min()?;
    let hi = *freqs.iter().max()?;
    if lo == 0 || hi * 10 < lo * 12 {
        return None;
    }
    let mid = (lo + hi) / 2;
    let p = cpus
        .iter()
        .filter(|c| c.base_khz > Some(mid))
        .map(|c| c.id)
        .collect();
    let e = cpus
        .iter()
        .filter(|c| c.base_khz <= Some(mid))
        .map(|c| c.id)
        .collect();
    Some((p, e))
}

pub fn read(root: &Path) -> Topology {
    let cpu_dir = root.join("devices/system/cpu");
    let mut topology = Topology::default();
    for id in online(&cpu_dir).iter() {
        let path = cpu_dir.join(format!("cpu{id}"));
        let siblings = text(&path.join("topology/thread_siblings_list"))
            .and_then(|t| CpuSet::parse_list(&t))
            .filter(|s| s.contains(id))
            .unwrap_or_else(|| [id].into_iter().collect());
        let l3 = l3_of(&path).map(
            |l3| match topology.l3.iter().position(|d| d.cpus == l3.cpus) {
                Some(i) => i,
                None => {
                    topology.l3.push(l3);
                    topology.l3.len() - 1
                }
            },
        );
        topology.cpus.push(Cpu {
            id,
            siblings,
            core_id: number(&path.join("topology/core_id")),
            cluster_id: number(&path.join("topology/cluster_id")),
            l3,
            kind: Kind::Only,
            base_khz: number(&path.join("cpufreq/base_frequency")),
            highest_perf: number(&path.join("acpi_cppc/highest_perf")),
        });
    }
    if let Some((p, e)) = kinds(root, &topology.cpus) {
        for cpu in &mut topology.cpus {
            if p.contains(cpu.id) {
                cpu.kind = Kind::Performance;
            } else if e.contains(cpu.id) {
                cpu.kind = Kind::Efficiency;
            }
        }
    }
    topology
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Domains { sim: usize, render: usize },
    Domain(usize),
    PerformanceCores,
    OneDomain,
    TooSmall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub sim: CpuSet,
    pub render: CpuSet,
    pub workers: CpuSet,
    pub io_workers: usize,
    pub why: Why,
}

impl Placement {
    pub fn partitioned(&self) -> bool {
        self.sim != self.workers
    }

    pub fn all(&self) -> CpuSet {
        self.sim.or(&self.render).or(&self.workers)
    }
}

fn io_count(topology: &Topology, set: &CpuSet) -> usize {
    topology
        .cores_in(set)
        .clamp(1, IO_MAX)
        .max(IO_MIN.min(set.len()))
}

pub fn place(topology: &Topology, allowed: &CpuSet) -> Placement {
    let online = topology.online();
    let usable = match online.and(allowed) {
        none if none.is_empty() => online,
        some => some,
    };
    let whole = |why| Placement {
        sim: usable,
        render: usable,
        workers: usable,
        io_workers: io_count(topology, &usable),
        why,
    };
    let mut domains: Vec<(usize, CpuSet)> = Vec::new();
    for (i, d) in topology.l3.iter().enumerate() {
        let cpus = d.cpus.and(&usable);
        if !cpus.is_empty() && !domains.iter().any(|(_, c)| *c == cpus) {
            domains.push((i, cpus));
        }
    }
    if domains.len() >= 2 {
        let Some((sim_at, sim)) = largest(topology, &domains, None) else {
            return whole(Why::TooSmall);
        };
        let rest = usable.without(&sim);
        if rest.len() < MIN_WORKER_CPUS {
            return whole(Why::TooSmall);
        }
        let Some((render_at, render)) = largest(topology, &domains, Some(sim_at)) else {
            return Placement {
                sim,
                render: sim,
                workers: rest,
                io_workers: io_count(topology, &rest),
                why: Why::Domain(sim_at),
            };
        };
        let workers = match rest.without(&render) {
            apart if apart.len() >= MIN_WORKER_CPUS => apart,
            _ => rest,
        };
        return Placement {
            sim,
            render,
            workers,
            io_workers: io_count(topology, &workers),
            why: Why::Domains {
                sim: sim_at,
                render: render_at,
            },
        };
    }
    let performance = topology.of_kind(Kind::Performance).and(&usable);
    let efficiency = topology.of_kind(Kind::Efficiency).and(&usable);
    if !performance.is_empty() && !efficiency.is_empty() {
        if efficiency.len() < MIN_WORKER_CPUS {
            return whole(Why::TooSmall);
        }
        return Placement {
            sim: usable,
            render: usable,
            workers: efficiency,
            io_workers: io_count(topology, &efficiency),
            why: Why::PerformanceCores,
        };
    }
    whole(Why::OneDomain)
}

fn largest(
    topology: &Topology,
    domains: &[(usize, CpuSet)],
    besides: Option<usize>,
) -> Option<(usize, CpuSet)> {
    domains
        .iter()
        .filter(|(i, cpus)| Some(*i) != besides && cpus.len() >= MIN_TITLE_CPUS)
        .max_by_key(|(i, cpus)| {
            (
                topology.l3[*i].size,
                cpus.len(),
                std::cmp::Reverse(cpus.first()),
            )
        })
        .copied()
}

pub fn allowed() -> CpuSet {
    crate::sys::affinity(0).map_or_else(|_| CpuSet::new(), CpuSet::from)
}

pub fn pin(tid: i32, cpus: &CpuSet) -> std::io::Result<()> {
    crate::sys::set_affinity(tid, &cpus.bits)
}

pub fn pin_current(cpus: &CpuSet) -> std::io::Result<()> {
    pin(0, cpus)
}

pub fn unpin_current() -> std::io::Result<()> {
    pin_current(&host().1.all())
}

pub fn host() -> &'static (Topology, Placement) {
    static HOST: std::sync::OnceLock<(Topology, Placement)> = std::sync::OnceLock::new();
    HOST.get_or_init(|| {
        let topology = read(Path::new("/sys"));
        let placement = place(&topology, &allowed());
        (topology, placement)
    })
}
