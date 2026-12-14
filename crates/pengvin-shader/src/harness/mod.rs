pub mod asm;
pub mod corpus;
pub mod dispatch;
pub mod draw;
pub mod generate;
pub mod instructions;
pub mod silicon;

use std::collections::BTreeMap;

use crate::gfx10::exec::{APPROX, EXEC, Effects, NAN, OPAQUE, PCREL, Program, Wave, num};
use crate::gfx10::{Fields, Operand};

pub const CODE: u64 = 0xffff_0000_0000_0000;
pub const PUSH_IN: u32 = 0;
pub const PUSH_OUT: u32 = 2;
pub const PUSH_BUDGET: u32 = 4;
pub const PUSH_TRACE: u32 = 5;
pub const PUSH_FROM: u32 = 7;
pub const PUSH_COUNT: u32 = 8;
pub const PUSH_LOW: u32 = 9;
pub const PUSH_HIGH: u32 = 11;
pub const PUSH_TRASH: u32 = 13;
pub const PUSH_ZERO: u32 = 15;
pub const PUSH_DWORDS: u32 = 16;
/// Set in a lane's stray word (with the offending instruction's offset) once an access left
/// every mapped range.
pub const STRAY: u32 = 0x8000_0000;

pub const IMAGE_SEED: u32 = 0x51ED_270B;
pub const INTERP_SEED: u32 = 0x1A7E_49B1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Mode {
    pub trace: bool,
    pub block: Option<u32>,
    /// Image loads take, lane by lane and in order, the dwords at this address instead of hashes:
    /// [`LOADS_PER_LANE`] a lane, what the console's code read from a capture's images.
    pub loads: Option<u64>,
}

pub const LOADS_PER_LANE: u32 = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub sgprs: Vec<u8>,
    pub vgprs: Vec<u8>,
    pub targets: Vec<u8>,
    pub lanes: usize,
    pub wave64: bool,
}

impl Layout {
    pub fn of(program: &Program) -> Self {
        let (sgprs, vgprs) = program.used();
        let mut targets: Vec<u8> = program
            .fields
            .iter()
            .filter_map(|f| match f {
                Fields::Exp { target, .. } => Some(*target),
                _ => None,
            })
            .collect();
        targets.sort_unstable();
        targets.dedup();
        Self { sgprs, vgprs, targets, lanes: program.lanes(), wave64: program.wave64 }
    }

    pub fn in_dwords(&self) -> usize {
        self.sgprs.len() + 64 * self.vgprs.len()
    }

    pub fn lane_dwords(&self) -> usize {
        self.sgprs.len() + 1 + self.vgprs.len() + 5 * self.targets.len() + 3
    }

    pub fn out_dwords(&self) -> usize {
        64 * self.lane_dwords()
    }

    pub fn entry_dwords(&self) -> usize {
        2 + self.sgprs.len() + self.vgprs.len()
    }

    pub fn trace_dwords(&self, count: usize) -> usize {
        64 * (1 + count * self.entry_dwords())
    }

    pub fn input(&self, wave: &Wave) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.in_dwords());
        out.extend(self.sgprs.iter().map(|&r| wave.s[usize::from(r)]));
        for &r in &self.vgprs {
            out.extend_from_slice(&wave.v[usize::from(r)]);
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Approximate,
    Exact,
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub severity: Severity,
    pub place: String,
    pub lane: Option<u8>,
    pub reference: u32,
    pub got: u32,
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.severity {
            Severity::Exact => "differs",
            Severity::Approximate => "is far",
        };
        match self.lane {
            Some(l) => write!(f, "{} lane {l} {kind}: reference {:#010x}, translated {:#010x}", self.place, self.reference, self.got),
            None => write!(f, "{} {kind}: reference {:#010x}, translated {:#010x}", self.place, self.reference, self.got),
        }
    }
}

pub fn existing(pixel: bool, exec: u64) -> u64 {
    if pixel { num::wqm(exec) } else { exec }
}

pub fn close(a: u32, b: u32) -> bool {
    if a == b {
        return true;
    }
    let (x, y) = (f32::from_bits(a), f32::from_bits(b));
    if x.is_nan() && y.is_nan() {
        return true;
    }
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    let scale = x.abs().max(y.abs());
    (x - y).abs() <= 2e-3 * scale + 1e-6
}

fn close16(a: u32, b: u32) -> bool {
    let half = |h: u32| num::f16_to_f32(h as u16).to_bits();
    close(half(a & 0xFFFF), half(b & 0xFFFF)) && close(half(a >> 16), half(b >> 16))
}

fn check(out: &mut Vec<Finding>, place: impl FnOnce() -> String, lane: Option<u8>, reference: u32, got: u32, taint: u8) {
    if reference == got || taint & (OPAQUE | PCREL) != 0 || out.len() >= 4096 {
        return;
    }
    if taint & NAN != 0 && num::nan32(reference) && num::nan32(got) {
        return;
    }
    if taint & APPROX != 0 && (close(reference, got) || close16(reference, got)) {
        return;
    }
    let severity = if taint & (APPROX | NAN) != 0 { Severity::Approximate } else { Severity::Exact };
    out.push(Finding { severity, place: place(), lane, reference, got });
}

pub fn register_name(code: u8) -> String {
    match code {
        106 => "vcc_lo".into(),
        107 => "vcc_hi".into(),
        108..=123 => format!("ttmp{}", code - 108),
        124 => "m0".into(),
        126 => "exec_lo".into(),
        127 => "exec_hi".into(),
        _ => format!("s{code}"),
    }
}

pub struct Record<'a> {
    pub layout: &'a Layout,
    pub words: &'a [u32],
}

impl Record<'_> {
    fn lane(&self, lane: usize) -> &[u32] {
        let n = self.layout.lane_dwords();
        &self.words[lane * n..(lane + 1) * n]
    }

    pub fn scalar(&self, lane: usize, code: u8) -> Option<u32> {
        let at = self.layout.sgprs.iter().position(|&r| r == code)?;
        Some(self.lane(lane)[at])
    }

    pub fn scc(&self, lane: usize) -> bool {
        self.lane(lane)[self.layout.sgprs.len()] != 0
    }

    pub fn vector(&self, lane: usize, reg: u8) -> Option<u32> {
        let at = self.layout.vgprs.iter().position(|&r| r == reg)?;
        Some(self.lane(lane)[self.layout.sgprs.len() + 1 + at])
    }

    pub fn budget_left(&self, lane: usize) -> u32 {
        self.lane(lane)[self.layout.lane_dwords() - 2]
    }

    pub fn strayed(&self, lane: usize) -> Option<u32> {
        let w = self.lane(lane)[self.layout.lane_dwords() - 1];
        (w != 0).then_some(w & !STRAY)
    }

    pub fn compare(&self, wave: &Wave, fx: &Effects, existing: u64) -> Vec<Finding> {
        let l = self.layout;
        let mut out = Vec::new();
        let ns = l.sgprs.len();
        let nv = l.vgprs.len();
        for lane in (0..l.lanes).filter(|k| existing >> k & 1 == 1) {
            let rec = self.lane(lane);
            let lane8 = Some(lane as u8);
            let ctl = wave.ctl;
            for (k, &r) in l.sgprs.iter().enumerate() {
                check(&mut out, || register_name(r), lane8, wave.s[usize::from(r)], rec[k], wave.st[usize::from(r)] | ctl);
            }
            check(&mut out, || "scc".into(), lane8, u32::from(wave.scc), rec[ns], wave.scc_t | ctl);
            for (k, &r) in l.vgprs.iter().enumerate().filter(|_| wave.seen >> lane & 1 == 1) {
                check(&mut out, || format!("v{r}"), lane8, wave.v[usize::from(r)][lane], rec[ns + 1 + k], wave.vt[usize::from(r)][lane] | ctl);
            }
            let exports = &rec[ns + 1 + nv..];
            for (k, &target) in l.targets.iter().enumerate() {
                let got = &exports[5 * k..5 * k + 5];
                let slot = fx.exports.get(&target);
                let written = slot.is_some_and(|s| s.lanes >> lane & 1 == 1);
                let taint = wave.ctl | wave.st[usize::from(EXEC)] | wave.st[usize::from(EXEC) + 1];
                check(&mut out, || format!("export {target} written"), lane8, u32::from(written), got[4], taint);
                if let Some(s) = slot.filter(|_| written && got[4] == 1) {
                    for c in 0..4 {
                        check(&mut out, || format!("export {target} channel {c}"), lane8, s.values[lane][c], got[c], s.taint[lane][c] | ctl);
                    }
                }
            }
            let side = rec[ns + 1 + nv + 5 * l.targets.len()];
            check(&mut out, || "image writes".into(), lane8, fx.side[lane], side, fx.side_t[lane] | ctl);
        }
        out
    }
}

pub fn compare_memory(base: u64, before: &[u8], after: &[u8], writes: &BTreeMap<u64, (u8, u8, u64)>, ctl: u8) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < before.len() {
        let end = (at + 4096).min(before.len());
        if before[at..end] == after[at..end] && writes.range(base + at as u64..base + end as u64).next().is_none() {
            at = end;
            continue;
        }
        for k in at..end {
            let addr = base + k as u64;
            let (expected, taint) = writes.get(&addr).map_or((before[k], 0), |&(b, t, _)| (b, t));
            if expected != after[k] && (taint | ctl) & (OPAQUE | APPROX) == 0 {
                out.push(Finding {
                    severity: Severity::Exact,
                    place: format!("memory {addr:#x}"),
                    lane: None,
                    reference: u32::from(expected),
                    got: u32::from(after[k]),
                });
                if out.len() >= 64 {
                    return out;
                }
            }
        }
        at = end;
    }
    out
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub index: usize,
    pub s: Vec<u32>,
    pub st: Vec<u8>,
    pub scc: bool,
    pub scc_t: u8,
    pub v: Vec<[u32; 64]>,
    pub vt: Vec<[u8; 64]>,
    pub seen: u64,
    pub ctl: u8,
}

impl Snapshot {
    pub fn take(layout: &Layout, index: usize, wave: &Wave) -> Self {
        Self {
            index,
            s: layout.sgprs.iter().map(|&r| wave.s[usize::from(r)]).collect(),
            st: layout.sgprs.iter().map(|&r| wave.st[usize::from(r)]).collect(),
            scc: wave.scc,
            scc_t: wave.scc_t,
            v: layout.vgprs.iter().map(|&r| wave.v[usize::from(r)]).collect(),
            vt: layout.vgprs.iter().map(|&r| wave.vt[usize::from(r)]).collect(),
            seen: wave.seen,
            ctl: wave.ctl,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Divergence {
    pub visit: usize,
    pub block: u32,
    pub offset: usize,
    pub findings: Vec<Finding>,
}

pub fn first_divergence(
    layout: &Layout,
    program: &Program,
    points: &[(u32, u32)],
    reference: &[Snapshot],
    trace: &[u32],
    visits: std::ops::Range<usize>,
    existing: u64,
) -> Result<Option<Divergence>, String> {
    let entry = layout.entry_dwords();
    let per_lane = 1 + visits.len() * entry;
    let ns = layout.sgprs.len();
    let block_of: BTreeMap<usize, u32> = points.iter().map(|&(b, off)| (off as usize, b)).collect();
    let first = visits.start;
    for visit in visits {
        let Some(snap) = reference.get(visit) else {
            let extra = (0..layout.lanes).filter(|k| existing >> k & 1 == 1).find(|&lane| trace[lane * per_lane] as usize > reference.len());
            return match extra {
                Some(lane) => Err(format!(
                    "the translated program reached {} block ends in lane {lane}, the reference {}",
                    trace[lane * per_lane],
                    reference.len()
                )),
                None => Ok(None),
            };
        };
        if snap.ctl & OPAQUE != 0 {
            return Ok(None);
        }
        let offset = program.insts[snap.index].offset;
        let block = block_of.get(&offset).copied().unwrap_or(u32::MAX);
        let mut findings = Vec::new();
        for lane in (0..layout.lanes).filter(|k| existing >> k & 1 == 1) {
            let lane8 = Some(lane as u8);
            let reached = trace[lane * per_lane] as usize;
            if reached <= visit {
                return Err(format!(
                    "the translated program stopped after {reached} block ends in lane {lane}, the reference reaches block end {visit} at {offset:#x}"
                ));
            }
            let e = &trace[lane * per_lane + 1 + (visit - first) * entry..][..entry];
            if e[0] != block {
                return Err(format!(
                    "at block end {visit} lane {lane} the translated program is in block {}, the reference in block {block} ({offset:#x})",
                    e[0]
                ));
            }
            for (k, &r) in layout.sgprs.iter().enumerate() {
                check(&mut findings, || register_name(r), lane8, snap.s[k], e[1 + k], snap.st[k] | snap.ctl);
            }
            check(&mut findings, || "scc".into(), lane8, u32::from(snap.scc), e[1 + ns], snap.scc_t | snap.ctl);
            for (k, &r) in layout.vgprs.iter().enumerate().filter(|_| snap.seen >> lane & 1 == 1) {
                check(&mut findings, || format!("v{r}"), lane8, snap.v[k][lane], e[2 + ns + k], snap.vt[k][lane] | snap.ctl);
            }
            findings.retain(|f| f.severity == Severity::Exact);
        }
        if !findings.is_empty() {
            return Ok(Some(Divergence { visit, block, offset, findings }));
        }
    }
    Ok(None)
}

pub fn writers(program: &Program, end: usize, place: &str) -> Vec<usize> {
    let wanted = |op: &Operand| match *op {
        Operand::Scalar { code, dwords } => (0..dwords).any(|k| register_name(code + k) == place),
        Operand::Vector { reg, dwords } => (0..dwords).any(|k| format!("v{}", reg.wrapping_add(k)) == place),
        _ => false,
    };
    let mut out = Vec::new();
    let mut i = end;
    loop {
        let inst = &program.insts[i];
        let name = inst.name().unwrap_or("");
        let hit = match &program.fields[i] {
            Fields::Sop { dst, .. } => dst.as_ref().is_some_and(wanted) || (place == "scc") || (name.contains("exec") && place.starts_with("exec")),
            Fields::Smem { data, .. } => data.as_ref().is_some_and(wanted),
            Fields::Valu(v) => {
                v.dst.as_ref().is_some_and(wanted)
                    || v.carry.as_ref().is_some_and(wanted)
                    || (name.starts_with("v_cmpx") && place.starts_with("exec"))
                    || (name == "v_swap_b32" && v.src.iter().any(wanted))
            }
            Fields::Vintrp { dst, .. } => wanted(dst),
            Fields::Ds { dst, .. } => dst.as_ref().is_some_and(wanted),
            Fields::Buffer { data, .. } => data.as_ref().is_some_and(wanted) && !name.contains("_store"),
            Fields::Image { data, .. } => wanted(data) && !name.contains("_store"),
            Fields::Flat { dst, .. } => dst.as_ref().is_some_and(wanted),
            _ => false,
        };
        if hit {
            out.push(i);
        }
        if i == 0 || program.points[i - 1] || program.insts[i - 1].offset + 4 * program.insts[i - 1].words.len() != inst.offset {
            break;
        }
        i -= 1;
    }
    out.reverse();
    out
}
