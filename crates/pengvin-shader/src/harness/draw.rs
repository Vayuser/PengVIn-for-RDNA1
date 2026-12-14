use std::collections::BTreeMap;

use crate::gfx10::exec::{EXEC, Effects, ExportSlot, Host, Interp, Machine, Origin, Program, Trap, Wave, num};

pub struct Stage<'a> {
    pub program: &'a Program,
    pub user: &'a [u32],
    pub first: u8,
    pub lds_bytes: usize,
}

pub struct Run {
    pub start: Wave,
    pub wave: Wave,
    pub fx: Effects,
    pub outcome: Result<(), Trap>,
}

fn users(wave: &mut Wave, stage: &Stage) {
    for (k, &value) in stage.user.iter().enumerate().take(32) {
        let r = usize::from(stage.first) + k;
        wave.s[r] = value;
        wave.so[r] = Origin::Scalar(r as u8).tag();
    }
}

pub fn mesh_wave(stage: &Stage, group: u32, wave: u32, threads: u32, vertices_per_group: u32) -> Option<Wave> {
    let lanes = stage.program.lanes() as u32;
    let mut w = Wave::new(stage.lds_bytes);
    users(&mut w, stage);
    let mut exec = 0u64;
    for lane in 0..lanes {
        let index = wave * lanes + lane;
        if index >= threads.max(1) {
            break;
        }
        exec |= 1 << lane;
        w.v[0][lane as usize] = index;
        w.v[5][lane as usize] = if vertices_per_group != 0 { group * vertices_per_group } else { group };
    }
    if exec == 0 {
        return None;
    }
    w.s[3] = w.s[3] & 0xF0FF_FFFF | (wave & 0xF) << 24;
    w.s[usize::from(EXEC)] = exec as u32;
    w.s[usize::from(EXEC) + 1] = (exec >> 32) as u32;
    Some(w)
}

pub fn execute(program: &Program, start: Wave, host: &mut dyn Host, code_base: u64, limit: u64) -> Run {
    let mut machine = Machine::new(program, start.clone(), host);
    machine.code_base = code_base;
    machine.limit = limit;
    let outcome = machine.run();
    Run { start, wave: machine.wave, fx: machine.fx, outcome }
}

pub struct Attributes<'a, H: Host> {
    pub inner: H,
    pub exports: &'a BTreeMap<u8, ExportSlot>,
    pub cntl: &'a [u32],
    pub vertex: [u8; 64],
}

impl<H: Host> Host for Attributes<'_, H> {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        self.inner.read(addr, out)
    }

    fn writable(&mut self, addr: u64, len: usize) -> bool {
        self.inner.writable(addr, len)
    }

    fn interp(&mut self, q: &Interp) -> Option<u32> {
        if matches!(q.kind, crate::gfx10::exec::InterpKind::P2) {
            return Some(match q.half {
                Some(_) => num::f16_to_f32(q.acc as u16).to_bits(),
                None => q.acc,
            });
        }
        let cntl = self.cntl.get(usize::from(q.attr)).copied().unwrap_or(0);
        if cntl >> 5 & 1 == 1 {
            return Some(0);
        }
        let slot = self.exports.get(&(32 + (cntl & 0x1F) as u8))?;
        let vertex = usize::from(self.vertex[usize::from(q.lane) & 63]);
        let raw = slot.values[vertex][usize::from(q.chan) & 3];
        Some(match q.half {
            None => raw,
            Some(high) => num::f16_to_f32(if high { (raw >> 16) as u16 } else { raw as u16 }).to_bits(),
        })
    }

    fn point(&mut self, index: usize, wave: &Wave) {
        self.inner.point(index, wave);
    }
}

pub fn pixel_wave(stage: &Stage, exports: &BTreeMap<u8, ExportSlot>) -> Option<(Wave, [u8; 64])> {
    let lanes = stage.program.lanes();
    let written = exports.get(&12).or_else(|| exports.values().next())?.lanes;
    let source: Vec<u8> = (0..64u8).filter(|l| written >> l & 1 == 1).collect();
    if source.is_empty() {
        return None;
    }
    let mut w = Wave::new(stage.lds_bytes);
    users(&mut w, stage);
    let mut vertex = [0u8; 64];
    let quads = lanes / 4;
    let mut exec = 0u64;
    for quad in 0..quads.min(source.len()) {
        for k in 0..4 {
            vertex[4 * quad + k] = source[quad * source.len() / quads.min(source.len())];
        }
        exec |= 0xF << (4 * quad);
    }
    w.s[usize::from(EXEC)] = exec as u32;
    w.s[usize::from(EXEC) + 1] = (exec >> 32) as u32;
    Some((w, vertex))
}
