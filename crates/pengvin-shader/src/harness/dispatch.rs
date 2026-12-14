
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::gfx10::exec::{Count, EXEC, Host, Machine, OPAQUE, Origin, Program, Trap, Wave};
use crate::native::ComputeIo;

pub const PAGE: usize = 4096;

pub const CPU_GROUPS: &str = "groups the loop guard cut, run on the CPU from memory as it was before the card: ";
pub const HEADS: &str = "heads of the loops the guard cut: ";

pub fn wave(io: &ComputeIo, wave64: bool, push: &[u32; 64], group: [u32; 3], wave: u32) -> Option<Wave> {
    let lanes: u32 = if wave64 { 64 } else { 32 };
    let size = io.threads.map(|t| t.max(1));
    let threads = size.iter().product::<u32>();
    let mut w = Wave::new(io.lds_bytes() as usize);
    let user = usize::from(io.user_sgprs()).min(32);
    w.s[..user].copy_from_slice(&push[..user]);
    for (r, so) in w.so[..user].iter_mut().enumerate() {
        *so = Origin::Scalar(r as u8).tag();
    }
    let (ids, info) = io.system_sgprs();
    for (c, slot) in ids.into_iter().enumerate() {
        if let Some(s) = slot {
            w.s[usize::from(s)] = group[c];
        }
    }
    if let Some(s) = info {
        w.s[usize::from(s)] = (threads.div_ceil(lanes) & 0x3f) | (wave & 0x3f) << 6 | (wave & 0x1f) << 20;
    }
    let mut exec = 0u64;
    for lane in 0..lanes {
        let index = wave * lanes + lane;
        if index >= threads {
            break;
        }
        exec |= 1 << lane;
        let at = [index % size[0], index / size[0] % size[1], index / (size[0] * size[1])];
        for c in 0..3 {
            w.v[c][lane as usize] = at[c];
        }
    }
    if exec == 0 {
        return None;
    }
    w.s[usize::from(EXEC)] = exec as u32;
    w.s[usize::from(EXEC) + 1] = (exec >> 32) as u32;
    Some(w)
}

pub struct Written {
    pub bytes: [u8; PAGE],
    pub taint: [u8; PAGE],
    pub set: [u64; PAGE / 64],
    pub by: [u32; PAGE / 4],
}

impl Written {
    pub fn has(&self, at: usize) -> bool {
        self.set[at / 64] >> (at % 64) & 1 != 0
    }

    /// Compare only written bytes that the interpreter actually knows.
    /// A set bit corresponds to a byte in little-endian dword order.
    pub fn compare_dword(&self, dword: usize, card: [u8; 4]) -> DwordComparison {
        let start = dword * 4;
        let mut out = DwordComparison { written: 0, known: 0, different: 0, expected: [0; 4] };
        for (k, byte) in card.into_iter().enumerate() {
            let at = start + k;
            if self.has(at) {
                out.written |= 1 << k;
                if self.taint[at] & OPAQUE == 0 {
                    out.known |= 1 << k;
                    out.expected[k] = self.bytes[at];
                    if byte != self.bytes[at] {
                        out.different |= 1 << k;
                    }
                }
            }
        }
        out
    }
}

pub struct DwordComparison {
    pub written: u8,
    pub known: u8,
    pub different: u8,
    /// Non-evidence bytes are zeroed, not copied from the card.
    pub expected: [u8; 4],
}

pub struct Shadow<M: FnMut(u64, &mut [u8]) -> bool> {
    memory: M,
    pub before: HashMap<u64, Option<Box<[u8; PAGE]>>>,
    pub written: HashMap<u64, Box<Written>>,
}

impl<M: FnMut(u64, &mut [u8]) -> bool> Shadow<M> {
    pub fn new(memory: M) -> Self {
        Self { memory, before: HashMap::new(), written: HashMap::new() }
    }

    fn page(&mut self, page: u64) -> Option<&[u8; PAGE]> {
        let memory = &mut self.memory;
        self.before
            .entry(page)
            .or_insert_with(|| {
                let mut bytes = Box::new([0u8; PAGE]);
                memory(page, &mut bytes[..]).then_some(bytes)
            })
            .as_deref()
    }

    fn absorb(&mut self, writes: std::collections::BTreeMap<u64, (u8, u8, u64)>, who: u32) {
        let mut current: Option<(u64, &mut Box<Written>)> = None;
        for (addr, (byte, taint, _)) in writes {
            let (page, at) = (addr & !(PAGE as u64 - 1), (addr % PAGE as u64) as usize);
            if current.as_ref().is_none_or(|c| c.0 != page) {
                let w = self
                    .written
                    .entry(page)
                    .or_insert_with(|| Box::new(Written { bytes: [0; PAGE], taint: [0; PAGE], set: [0; PAGE / 64], by: [0; PAGE / 4] }));
                current = Some((page, w));
            }
            let w = &mut current.as_mut().unwrap().1;
            w.bytes[at] = byte;
            w.taint[at] = taint;
            w.set[at / 64] |= 1 << (at % 64);
            w.by[at / 4] = who;
        }
    }
}

impl<M: FnMut(u64, &mut [u8]) -> bool> Host for Shadow<M> {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        let mut done = 0usize;
        while done < out.len() {
            let at = addr.wrapping_add(done as u64);
            let (page, from) = (at & !(PAGE as u64 - 1), (at % PAGE as u64) as usize);
            let n = (PAGE - from).min(out.len() - done);
            let Some(bytes) = self.page(page) else {
                return false;
            };
            out[done..done + n].copy_from_slice(&bytes[from..from + n]);
            if let Some(w) = self.written.get(&page) {
                for k in 0..n {
                    if w.has(from + k) {
                        out[done + k] = w.bytes[from + k];
                    }
                }
            }
            done += n;
        }
        true
    }

    fn read_taint(&mut self, addr: u64, out: &mut [u8]) {
        out.fill(0);
        let mut done = 0usize;
        while done < out.len() {
            let at = addr.wrapping_add(done as u64);
            let (page, from) = (at & !(PAGE as u64 - 1), (at % PAGE as u64) as usize);
            let n = (PAGE - from).min(out.len() - done);
            if let Some(w) = self.written.get(&page) {
                for k in 0..n {
                    if w.has(from + k) {
                        out[done + k] = w.taint[from + k];
                    }
                }
            }
            done += n;
        }
    }

    fn writable(&mut self, addr: u64, len: usize) -> bool {
        let last = addr.wrapping_add(len.max(1) as u64 - 1);
        self.page(addr & !(PAGE as u64 - 1)).is_some() && self.page(last & !(PAGE as u64 - 1)).is_some()
    }

    fn executes_images(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone)]
pub struct Stuck {
    pub group: [u32; 3],
    pub wave: u32,
    pub trap: Trap,
}

#[derive(Debug, Clone, Default)]
pub struct Ran {
    pub waves: u32,
    pub steps: u64,
    pub stuck: Option<Stuck>,
    pub late: bool,
}

pub fn waves_of(io: &ComputeIo, wave64: bool) -> u32 {
    io.threads.map(|t| t.max(1)).iter().product::<u32>().div_ceil(if wave64 { 64 } else { 32 })
}

#[derive(Clone, Copy)]
pub struct Dispatch<'a> {
    pub program: &'a Program,
    pub io: &'a ComputeIo,
    pub push: &'a [u32; 64],
}

impl<'a> Dispatch<'a> {
    pub fn new(program: &'a Program, io: &'a ComputeIo, push: &'a [u32; 64]) -> Self {
        Self { program, io, push }
    }

    /// It stops at the first wave that cannot go on: what later waves would write is then unknown.
    pub fn run<M: FnMut(u64, &mut [u8]) -> bool>(
        self,
        groups: [u32; 3],
        shadow: &mut Shadow<M>,
        steps: u64,
    ) -> Ran {
        self.run_until(groups, shadow, steps, None)
    }

    pub fn run_until<M: FnMut(u64, &mut [u8]) -> bool>(
        self,
        groups: [u32; 3],
        shadow: &mut Shadow<M>,
        steps: u64,
        until: Option<std::time::Instant>,
    ) -> Ran {
        self.run_window_until(groups, 0, shadow, steps, until)
    }

    pub fn run_window_until<M: FnMut(u64, &mut [u8]) -> bool>(
        self,
        groups: [u32; 3],
        first: u32,
        shadow: &mut Shadow<M>,
        steps: u64,
        until: Option<std::time::Instant>,
    ) -> Ran {
        let window = (0..groups[2]).flat_map(|z| {
            (0..groups[1]).flat_map(move |y| (first..groups[0]).map(move |x| [x, y, z]))
        });
        self.run_these(window, shadow, steps, until)
    }

    pub fn run_groups<M: FnMut(u64, &mut [u8]) -> bool>(
        self,
        chosen: &[[u32; 3]],
        shadow: &mut Shadow<M>,
        steps: u64,
    ) -> Ran {
        self.run_these(chosen.iter().copied(), shadow, steps, None)
    }

    pub fn run_group<M: FnMut(u64, &mut [u8]) -> bool>(
        self,
        group: [u32; 3],
        shadow: &mut Shadow<M>,
        steps: u64,
        heads: &[usize],
    ) -> Group {
        let mut out = Group { steps: 0, stuck: None, turns: vec![0; heads.len()], entries: vec![0; heads.len()] };
        let mut counted: Vec<Vec<Count>> = Vec::new();
        let ended = self.one_group(group, 0, shadow, steps, heads, &mut out.steps, &mut counted);
        for wave in counted {
            for ((most, entries), n) in out.turns.iter_mut().zip(out.entries.iter_mut()).zip(wave) {
                *most = (*most).max(n.most);
                *entries = (*entries).max(n.entries);
            }
        }
        out.stuck = ended.err();
        out
    }

    pub fn run_all<M: Fn(u64, &mut [u8]) -> bool + Sync>(
        self,
        groups: [u32; 3],
        memory: M,
        steps: u64,
        heads: &[usize],
        until: std::time::Instant,
        bytes: usize,
    ) -> All {
        let total = groups.iter().map(|&g| u64::from(g)).product::<u64>();
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(2).clamp(1, 16);
        let next = AtomicU64::new(0);
        let late = AtomicBool::new(false);
        let full = AtomicBool::new(false);
        let pages: Mutex<(Pages, usize)> = Mutex::new((HashMap::new(), 0));
        let ran: Mutex<HashMap<[u32; 3], GroupRun>> = Mutex::new(HashMap::new());
        let wrote: Mutex<HashMap<u64, Wrote>> = Mutex::new(HashMap::new());
        let read = |at: u64, out: &mut [u8]| {
            let known = pages.lock().unwrap_or_else(|e| e.into_inner()).0.get(&at).cloned();
            let page = match known {
                Some(page) => page,
                None => {
                    let mut fresh = Box::new([0u8; PAGE]);
                    let fresh = memory(at, &mut fresh[..]).then(|| Arc::<[u8; PAGE]>::from(fresh));
                    let mut all = pages.lock().unwrap_or_else(|e| e.into_inner());
                    if !all.0.contains_key(&at) {
                        all.1 += PAGE;
                        if all.1 > bytes {
                            full.store(true, Ordering::Relaxed);
                        }
                    }
                    all.0.entry(at).or_insert(fresh).clone()
                }
            };
            match page {
                Some(page) => {
                    out.copy_from_slice(&page[..out.len()]);
                    true
                }
                None => false,
            }
        };
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        if std::time::Instant::now() >= until {
                            late.store(true, Ordering::Relaxed);
                            return;
                        }
                        if full.load(Ordering::Relaxed) {
                            return;
                        }
                        let n = next.fetch_add(1, Ordering::Relaxed);
                        if n >= total {
                            return;
                        }
                        let (x, y) = (u64::from(groups[0]), u64::from(groups[1]));
                        let group = [(n % x) as u32, (n / x % y) as u32, (n / (x * y)) as u32];
                        let mut shadow = Shadow::new(read);
                        let one = self.run_group(group, &mut shadow, steps, heads);
                        let outcome = match one.stuck {
                            None => Outcome::Ended,
                            Some((_, Trap::Limit { offset })) => Outcome::Limit(offset),
                            Some((wave, trap)) => {
                                let mut how = format!("wave {wave}: {trap}");
                                if let Trap::Fault { origins, .. } = &trap {
                                    let from: Vec<Origin> = origins.iter().filter_map(|&o| Origin::of(o)).collect();
                                    how.push_str(&format!(", the address from {from:x?}"));
                                }
                                Outcome::Stuck(how)
                            }
                        };
                        {
                            let mut all = wrote.lock().unwrap_or_else(|e| e.into_inner());
                            for (&page, w) in &shadow.written {
                                let into = all.entry(page).or_insert_with(|| Wrote { set: Box::new([0; PAGE / 64]), groups: 0 });
                                into.groups += 1;
                                for (a, b) in into.set.iter_mut().zip(w.set.iter()) {
                                    *a |= b;
                                }
                            }
                        }
                        let run = GroupRun {
                            outcome,
                            steps: one.steps,
                            turns: one.turns,
                            entries: one.entries,
                            pages: shadow.before.keys().copied().collect(),
                            wrote: shadow.written.keys().copied().collect(),
                        };
                        ran.lock().unwrap_or_else(|e| e.into_inner()).insert(group, run);
                    }
                });
            }
        });
        All {
            groups: ran.into_inner().unwrap_or_else(|e| e.into_inner()),
            pages: pages.into_inner().unwrap_or_else(|e| e.into_inner()).0,
            wrote: wrote.into_inner().unwrap_or_else(|e| e.into_inner()),
            workers,
            late: late.load(Ordering::Relaxed) && next.load(Ordering::Relaxed) < total,
            full: full.load(Ordering::Relaxed),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn one_group<M: FnMut(u64, &mut [u8]) -> bool>(
        self,
        group: [u32; 3],
        first: u32,
        shadow: &mut Shadow<M>,
        steps: u64,
        heads: &[usize],
        taken: &mut u64,
        counted: &mut Vec<Vec<Count>>,
    ) -> Result<u32, (u32, Trap)> {
        let Dispatch { program, io, push } = self;
        let per_group = waves_of(io, program.wave64);
        let mut live: Vec<(u32, Wave, usize)> = (0..per_group).filter_map(|k| Some((k, wave(io, program.wave64, push, group, k)?, 0))).collect();
        counted.clear();
        counted.resize(per_group as usize, heads.iter().map(|&h| Count::new(h, program.loop_span(h))).collect());
        let shared = live.len() > 1;
        let mut lds = Wave::new(io.lds_bytes() as usize);
        let mut ended = 0;
        while !live.is_empty() {
            let mut next = Vec::with_capacity(live.len());
            for (k, mut w, from) in live {
                if shared {
                    std::mem::swap(&mut w.lds, &mut lds.lds);
                    std::mem::swap(&mut w.lds_t, &mut lds.lds_t);
                    std::mem::swap(&mut w.lds_step, &mut lds.lds_step);
                }
                let mut machine = Machine::new(program, w, shadow);
                machine.code_base = super::CODE;
                machine.limit = steps;
                machine.counts = std::mem::take(&mut counted[k as usize]);
                let outcome = machine.run_from(from, shared);
                *taken += machine.fx.steps;
                let Machine { wave: mut w, fx, counts, .. } = machine;
                counted[k as usize] = counts;
                shadow.absorb(fx.writes, first + k);
                if shared {
                    std::mem::swap(&mut w.lds, &mut lds.lds);
                    std::mem::swap(&mut w.lds_t, &mut lds.lds_t);
                    std::mem::swap(&mut w.lds_step, &mut lds.lds_step);
                }
                match outcome {
                    Ok(Some(at)) => next.push((k, w, at)),
                    Ok(None) => ended += 1,
                    Err(trap) => return Err((k, trap)),
                }
            }
            live = next;
        }
        Ok(ended)
    }

    fn run_these<M: FnMut(u64, &mut [u8]) -> bool>(
        self,
        groups: impl Iterator<Item = [u32; 3]>,
        shadow: &mut Shadow<M>,
        steps: u64,
        until: Option<std::time::Instant>,
    ) -> Ran {
        let Dispatch { program, io, .. } = self;
        let per_group = waves_of(io, program.wave64);
        let mut ran = Ran::default();
        let mut ordinal = 0u32;
        let mut counted = Vec::new();
        for group in groups {
            if until.is_some_and(|until| std::time::Instant::now() >= until) {
                ran.late = true;
                return ran;
            }
            let first = ordinal;
            ordinal += per_group;
            match self.one_group(group, first, shadow, steps, &[], &mut ran.steps, &mut counted) {
                Ok(ended) => ran.waves += ended,
                Err((wave, trap)) => {
                    ran.stuck = Some(Stuck { group, wave, trap });
                    return ran;
                }
            }
        }
        ran
    }
}

pub struct Group {
    pub steps: u64,
    pub stuck: Option<(u32, Trap)>,
    pub turns: Vec<u64>,
    pub entries: Vec<u64>,
}

pub enum Outcome {
    Ended,
    Limit(usize),
    Stuck(String),
}

pub struct GroupRun {
    pub outcome: Outcome,
    pub steps: u64,
    pub turns: Vec<u64>,
    pub entries: Vec<u64>,
    pub pages: Vec<u64>,
    pub wrote: Vec<u64>,
}

pub struct Wrote {
    pub set: Box<[u64; PAGE / 64]>,
    pub groups: u32,
}

pub type Pages = HashMap<u64, Option<Arc<[u8; PAGE]>>>;

pub struct All {
    pub groups: HashMap<[u32; 3], GroupRun>,
    pub pages: Pages,
    pub wrote: HashMap<u64, Wrote>,
    pub workers: usize,
    pub late: bool,
    pub full: bool,
}
