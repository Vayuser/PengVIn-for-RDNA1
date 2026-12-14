use std::collections::{BTreeMap, BTreeSet};

use super::Layout;
use crate::gfx10::exec::{EXEC, Effects, Host, Machine, Origin, Program, Trap, Wave, num};
use crate::gfx10::{Fields, Instruction};

pub const SLICE: usize = 64 << 10;
pub const BACKGROUND: (u64, u64) = (0x4000_0000, 0x1_4800_0000);
pub const BLOCK: usize = 2 << 20;
pub const WINDOW: (u64, u64) = (0x4400_0000, 0x6400_0000);
pub const SPAN: u64 = 1 << 20;
const OBJECT: u32 = 256;

pub fn background(at: u64) -> u32 {
    0x4000_0000 + (num::mix((at as u32 & (BLOCK as u32 - 1)) >> 2) % (16 << 20)) * 4
}

pub fn background_block() -> Vec<u8> {
    (0..BLOCK as u64 / 4).flat_map(|k| background(4 * k).to_le_bytes()).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Raw(u32),
    Ptr(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cell {
    S(u8),
    V(u8, u8),
    M(u32),
}

#[derive(Clone, Debug)]
pub struct Seed {
    pub salt: u32,
    pub cells: BTreeMap<Cell, Value>,
    pub fixed: BTreeSet<Cell>,
    pub bump: u32,
    pub exec: u64,
    rng: u32,
}

pub struct Case {
    pub wave: Wave,
    pub memory: Vec<u8>,
}

pub struct Ready {
    pub seed: Seed,
    pub case: Case,
    pub wave: Wave,
    pub fx: Effects,
    pub touched: Vec<u32>,
}

pub enum Outcome {
    Ready(Box<Ready>),
    Rejected(Trap),
}

struct SliceHost<'a> {
    base: u64,
    memory: &'a [u8],
    touched: Vec<bool>,
}

impl Host for SliceHost<'_> {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        let end = addr + out.len() as u64;
        if addr >= self.base && end <= self.base + self.memory.len() as u64 {
            let at = (addr - self.base) as usize;
            out.copy_from_slice(&self.memory[at..at + out.len()]);
            for k in (at / 4)..=((at + out.len() - 1) / 4) {
                self.touched[k] = true;
            }
            return true;
        }
        if addr < BACKGROUND.0 || end > BACKGROUND.1 {
            return false;
        }
        if addr < WINDOW.1 && end > WINDOW.0 {
            let rel = addr.saturating_sub(WINDOW.0) % SPAN;
            if addr < WINDOW.0 || rel < SLICE as u64 || rel + out.len() as u64 > SPAN {
                return false;
            }
        }
        for (k, slot) in out.iter_mut().enumerate() {
            let at = addr + k as u64;
            *slot = background(at & !3).to_le_bytes()[(at & 3) as usize];
        }
        true
    }

    fn writable(&mut self, addr: u64, len: usize) -> bool {
        addr >= self.base && addr + len as u64 <= self.base + self.memory.len() as u64
    }
}

const INTERESTING: [u32; 32] = [
    0,
    1,
    2,
    3,
    4,
    5,
    7,
    8,
    15,
    16,
    31,
    32,
    63,
    64,
    255,
    256,
    0xFFFF,
    0x8000_0000,
    0xFFFF_FFFF,
    0x7FFF_FFFF,
    0x3F80_0000,
    0xBF80_0000,
    0x3F00_0000,
    0x8000_0001,
    0x42C8_0000,
    0x3A83_126F,
    0xBE80_0000,
    0x4120_0000,
    0x3EAA_AAAB,
    0x4049_0FDB,
    0xC2C8_0000,
    0x3DCC_CCCD,
];

impl Seed {
    pub fn new(salt: u32, lanes: usize, full_exec: bool) -> Self {
        let mut seed = Self { salt, cells: BTreeMap::new(), fixed: BTreeSet::new(), bump: 0x1000, exec: 0, rng: num::mix(salt ^ 0xA5A5_5A5A) | 1 };
        let all = if lanes == 64 { u64::MAX } else { (1 << lanes) - 1 };
        seed.exec = if full_exec {
            all
        } else {
            match seed.next() % 4 {
                0 => all,
                1 => 0xF,
                2 => num::wqm((u64::from(seed.next()) | u64::from(seed.next()) << 32) & all).max(0xF) & all,
                _ => num::wqm((u64::from(seed.next()) & u64::from(seed.next()) | u64::from(seed.next()) << 32) & all).max(0xF0) & all,
            }
        };
        seed
    }

    fn next(&mut self) -> u32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        self.rng
    }

    fn pointer(&self, key: u32) -> u32 {
        (num::mix(self.salt ^ key.wrapping_mul(0x9E37_79B1)) % (SLICE as u32 / 4)) * 4
    }

    fn alloc(&mut self, bytes: u32) -> u32 {
        let size = bytes.next_multiple_of(64);
        if self.bump + size > SLICE as u32 - 64 {
            self.bump = 0x1000;
        }
        let at = self.bump;
        self.bump += size;
        at
    }

    fn vector_default(&self, reg: u8, lane: u8, base: u32) -> u32 {
        let key = 0x0100_0000 | u32::from(reg) << 8 | u32::from(lane);
        let h = num::mix(self.salt ^ key.wrapping_mul(0x85EB_CA6B));
        match self.salt % 4 {
            0 => base + self.pointer(key),
            1 => num::unit(h),
            2 => h % 17,
            _ => ((h >> 8) as f32 * (16.0 / 16_777_216.0) - 8.0).to_bits(),
        }
    }

    pub fn build(&self, layout: &Layout, base: u64, lds_bytes: usize) -> Case {
        let base32 = base as u32;
        let resolve = |v: Value| match v {
            Value::Raw(x) => x,
            Value::Ptr(at) => base32.wrapping_add(at),
        };
        let mut memory = vec![0u8; SLICE];
        for (k, chunk) in memory.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            chunk.copy_from_slice(&(base32 + self.pointer(k as u32)).to_le_bytes());
        }
        let mut wave = Wave::new(lds_bytes);
        wave.lds_t.fill(0);
        for &r in &layout.sgprs {
            let k = usize::from(r);
            wave.s[k] = base32 + self.pointer(0x0200_0000 | u32::from(r));
            wave.so[k] = Origin::Scalar(r).tag();
        }
        for &r in &layout.vgprs {
            for lane in 0..64u8 {
                wave.v[usize::from(r)][usize::from(lane)] = self.vector_default(r, lane, base32);
                wave.vo[usize::from(r)][usize::from(lane)] = Origin::Vector(r, lane).tag();
            }
        }
        for (&cell, &value) in &self.cells {
            let x = resolve(value);
            match cell {
                Cell::S(r) => wave.s[usize::from(r)] = x,
                Cell::V(r, lane) => wave.v[usize::from(r)][usize::from(lane)] = x,
                Cell::M(at) => {
                    if let Some(slot) = memory.get_mut(at as usize..at as usize + 4) {
                        slot.copy_from_slice(&x.to_le_bytes());
                    }
                }
            }
        }
        wave.s[usize::from(EXEC)] = self.exec as u32;
        wave.s[usize::from(EXEC) + 1] = if layout.wave64 { (self.exec >> 32) as u32 } else { 0 };
        wave.so[usize::from(EXEC)] = 0;
        wave.so[usize::from(EXEC) + 1] = 0;
        Case { wave, memory }
    }

    fn cell(&self, tag: u64, base: u64) -> Option<Cell> {
        match Origin::of(tag)? {
            Origin::Scalar(r) if r != EXEC && r != EXEC + 1 => Some(Cell::S(r)),
            Origin::Vector(r, lane) => Some(Cell::V(r, lane)),
            Origin::Memory(at) => {
                let rel = at.checked_sub(base)?;
                (rel < SLICE as u64).then_some(Cell::M(rel as u32 & !3))
            }
            _ => None,
        }
    }

    fn fix(&mut self, cell: Option<Cell>, value: impl FnOnce(&mut Self) -> Value) -> bool {
        match cell {
            Some(c) if !self.fixed.contains(&c) => {
                let v = value(self);
                self.cells.insert(c, v);
                self.fixed.insert(c);
                true
            }
            _ => false,
        }
    }

    fn shape(&mut self, origins: &[u64; 6], base: u64, scalar: bool) -> bool {
        let [w0, w1, w2, w3] = [0, 1, 2, 3].map(|k| self.cell(origins[k], base));
        if w0.is_none() || w1.is_none() || w0.is_some_and(|c| self.fixed.contains(&c)) {
            return false;
        }
        let pick = self.next();
        let object = self.alloc(OBJECT);
        let (stride, records, oob) = if scalar {
            (0, if pick.is_multiple_of(8) { 24 } else { OBJECT }, 0)
        } else {
            match pick % 6 {
                0 => (0, OBJECT, 3),
                1 => (0, OBJECT - 6, 3),
                2 => (16, OBJECT / 16, 1),
                3 => (8, OBJECT / 8, 0),
                4 => (32, OBJECT / 32, 0),
                _ => (4, OBJECT / 4, 2),
            }
        };
        const FORMATS: [u32; 16] = [22, 22, 22, 20, 64, 74, 77, 77, 56, 61, 13, 29, 71, 65, 7, 5];
        let format = FORMATS[(pick >> 8) as usize % FORMATS.len()];
        let select = match pick >> 16 & 7 {
            0 => 4 | 5 << 3 | 6 << 6 | 1 << 9,
            1 => 6 | 5 << 3 | 4 << 6 | 7 << 9,
            _ => 4 | 5 << 3 | 6 << 6 | 7 << 9,
        };
        self.fix(w0, |_| Value::Ptr(object));
        self.fix(w1, |_| Value::Raw(stride << 16));
        self.fix(w2, |_| Value::Raw(records));
        self.fix(w3, |_| Value::Raw(select | format << 12 | oob << 28));
        true
    }

    fn settle(&mut self, origins: &[u64; 6], base: u64) -> bool {
        let idx = self.cell(origins[4], base);
        let off = self.cell(origins[5], base);
        let a = self.fix(idx, |s| Value::Raw(s.next() % 40));
        let b = self.fix(off, |s| Value::Raw(4 * (s.next() % 10)));
        a || b
    }

    fn repair(&mut self, program: &Program, trap: &Trap, base: u64) -> bool {
        let Trap::Fault { offset, origins, .. } = trap else {
            return false;
        };
        let Some(i) = program.index(*offset) else {
            return false;
        };
        let name = program.insts[i].name().unwrap_or("");
        match &program.fields[i] {
            Fields::Smem { .. } if name.starts_with("s_buffer") => self.shape(origins, base, true) || self.settle(origins, base),
            Fields::Buffer { .. } => self.shape(origins, base, false) || self.settle(origins, base),
            Fields::Smem { .. } | Fields::Flat { .. } => {
                let [lo, hi, add] = [0, 1, 2].map(|k| self.cell(origins[k], base));
                self.fix(hi, |_| Value::Raw(0))
                    || self.fix(lo, |s| {
                        let at = s.alloc(2 * OBJECT);
                        Value::Ptr(at)
                    })
                    || self.fix(add, |s| Value::Raw(4 * (s.next() % 16)))
            }
            _ => false,
        }
    }

    pub fn mutate(&self, layout: &Layout, touched: &[u32], salt: u32) -> Self {
        let mut child = self.clone();
        child.rng = num::mix(self.rng ^ salt) | 1;
        if salt % 3 == 1 {
            let style = child.next() % 4;
            for &k in touched {
                let cell = Cell::M(4 * k);
                if child.fixed.contains(&cell) {
                    continue;
                }
                let h = child.next();
                let value = match style {
                    0 => num::unit(h),
                    1 => h % 9,
                    2 => ((h >> 8) as f32 * (4.0 / 16_777_216.0) - 2.0).to_bits(),
                    _ if h.is_multiple_of(4) => INTERESTING[(h >> 8) as usize % INTERESTING.len()],
                    _ => continue,
                };
                child.cells.insert(cell, Value::Raw(value));
            }
            return child;
        }
        let count = 1 + child.next() % 6;
        for _ in 0..count {
            let pick = child.next();
            let cell = match pick % 3 {
                0 if !layout.sgprs.is_empty() => Cell::S(layout.sgprs[(pick >> 4) as usize % layout.sgprs.len()]),
                1 if !touched.is_empty() => Cell::M(4 * touched[(pick >> 4) as usize % touched.len()]),
                _ if !layout.vgprs.is_empty() => {
                    let reg = layout.vgprs[(pick >> 4) as usize % layout.vgprs.len()];
                    if pick >> 2 & 1 == 0 {
                        let value = Value::Raw(INTERESTING[child.next() as usize % INTERESTING.len()]);
                        for lane in 0..64 {
                            if !child.fixed.contains(&Cell::V(reg, lane)) {
                                child.cells.insert(Cell::V(reg, lane), value);
                            }
                        }
                        continue;
                    }
                    Cell::V(reg, (pick >> 16) as u8 & 63)
                }
                _ => continue,
            };
            if matches!(cell, Cell::S(r) if r == EXEC || r == EXEC + 1) || child.fixed.contains(&cell) {
                continue;
            }
            let value = INTERESTING[child.next() as usize % INTERESTING.len()];
            child.cells.insert(cell, Value::Raw(value));
        }
        child
    }
}

pub fn run(program: &Program, layout: &Layout, mut seed: Seed, base: u64, lds_bytes: usize, limit: u64) -> Outcome {
    let mut shaped: BTreeSet<usize> = BTreeSet::new();
    let mut last = Trap::Limit { offset: 0 };
    for _ in 0..96 {
        let case = seed.build(layout, base, lds_bytes);
        let mut host = SliceHost { base, memory: &case.memory, touched: vec![false; SLICE / 4] };
        let mut machine = Machine::new(program, case.wave.clone(), &mut host);
        machine.limit = limit;
        machine.code_base = super::CODE;
        let result = machine.run();
        let (wave, fx) = (machine.wave, machine.fx);
        match result {
            Ok(()) => {
                let mut again = false;
                for (offset, _, origins) in &fx.views {
                    let scalar = origins[4] == 0 && program.index(*offset).is_some_and(|i| matches!(program.fields[i], Fields::Smem { .. }));
                    if shaped.insert(*offset) && seed.shape(origins, base, scalar) {
                        again = true;
                    }
                }
                if again {
                    for (offset, _, origins) in &fx.views {
                        if program.index(*offset).is_some_and(|i| matches!(program.fields[i], Fields::Buffer { .. })) {
                            seed.settle(origins, base);
                        }
                    }
                    continue;
                }
                let touched = host.touched.iter().enumerate().filter(|(_, t)| **t).map(|(k, _)| k as u32).collect();
                return Outcome::Ready(Box::new(Ready { seed, case, wave, fx, touched }));
            }
            Err(trap) => {
                if !seed.repair(program, &trap, base) {
                    return Outcome::Rejected(trap);
                }
                last = trap;
            }
        }
    }
    Outcome::Rejected(last)
}

struct TracedHost<'a> {
    inner: SliceHost<'a>,
    layout: &'a Layout,
    snapshots: Vec<super::Snapshot>,
    keep: usize,
}

impl Host for TracedHost<'_> {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        self.inner.read(addr, out)
    }

    fn writable(&mut self, addr: u64, len: usize) -> bool {
        self.inner.writable(addr, len)
    }

    fn point(&mut self, index: usize, wave: &Wave) {
        if self.snapshots.len() < self.keep {
            self.snapshots.push(super::Snapshot::take(self.layout, index, wave));
        }
    }
}

pub fn reference(program: &Program, layout: &Layout, case: &Case, base: u64, limit: u64, keep: usize) -> (Result<(), Trap>, Wave, Effects, Vec<super::Snapshot>) {
    let mut host = TracedHost {
        inner: SliceHost { base, memory: &case.memory, touched: vec![false; SLICE / 4] },
        layout,
        snapshots: Vec::new(),
        keep,
    };
    let mut machine = Machine::new(program, case.wave.clone(), &mut host);
    machine.limit = limit;
    machine.code_base = super::CODE;
    let result = machine.run();
    let (wave, fx) = (machine.wave, machine.fx);
    (result, wave, fx, host.snapshots)
}

struct Watching<'a> {
    inner: SliceHost<'a>,
    at: usize,
    keep: usize,
    waves: Vec<Wave>,
}

impl Host for Watching<'_> {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        self.inner.read(addr, out)
    }

    fn writable(&mut self, addr: u64, len: usize) -> bool {
        self.inner.writable(addr, len)
    }

    fn looks_ahead(&self) -> bool {
        true
    }

    fn ahead(&mut self, inst: &Instruction, _: &Fields, wave: &Wave) {
        if inst.offset == self.at && self.waves.len() < self.keep {
            self.waves.push(wave.clone());
        }
    }
}

pub fn before(program: &Program, case: &Case, base: u64, limit: u64, at: usize, keep: usize) -> Vec<Wave> {
    let mut host = Watching { inner: SliceHost { base, memory: &case.memory, touched: vec![false; SLICE / 4] }, at, keep, waves: Vec::new() };
    let mut machine = Machine::new(program, case.wave.clone(), &mut host);
    machine.limit = limit;
    machine.code_base = super::CODE;
    let _ = machine.run();
    drop(machine);
    host.waves
}
