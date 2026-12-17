
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use super::{Root, Site, track};
use crate::gfx10::exec::{EXEC, Host, Machine, Program, Trap, Wave};
use crate::gfx10::{Encoding, Instruction, decode};
use crate::spirv::cfg::Cfg;

const BASE_A: u64 = 0;
const BASE: u64 = 0x1_F000_0004;
const S_ENDPGM: u32 = 0xBF81_0000;
const LIMIT: u64 = 20_000;
const DATA: usize = 64;
const COUNTERS: [u8; 4] = [100, 101, 102, 103];

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        Self((z ^ (z >> 31)) | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Copy>(&mut self, xs: &[T]) -> T {
        xs[self.below(xs.len() as u64) as usize]
    }

    fn word(&mut self) -> u32 {
        self.next() as u32
    }
}

fn opcodes() -> &'static HashMap<Encoding, Vec<u16>> {
    static TABLE: OnceLock<HashMap<Encoding, Vec<u16>>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let classes: [(Encoding, std::ops::Range<u16>); 19] = [
            (Encoding::Sop2, 0..0x60),
            (Encoding::Sop1, 0..0x100),
            (Encoding::Sopc, 0..0x80),
            (Encoding::Sopk, 0..0x20),
            (Encoding::Sopp, 0..0x80),
            (Encoding::Smem, 0..0x100),
            (Encoding::Vop1, 0..0x100),
            (Encoding::Vop2, 0..0x40),
            (Encoding::Vopc, 0..0x100),
            (Encoding::Vop3, 0..0x400),
            (Encoding::Vop3p, 0..0x80),
            (Encoding::Vintrp, 0..4),
            (Encoding::Ds, 0..0x100),
            (Encoding::Mubuf, 0..0x80),
            (Encoding::Mtbuf, 0..0x10),
            (Encoding::Mimg, 0..0x100),
            (Encoding::Flat, 0..0x80),
            (Encoding::Global, 0..0x80),
            (Encoding::Scratch, 0..0x80),
        ];
        let mut out = HashMap::new();
        for (enc, ops) in classes {
            let mut kept = Vec::new();
            for op in ops {
                let Some(name) = Instruction::new(0, enc, op, Vec::new()).name() else {
                    continue;
                };
                if matches!(name, "s_endpgm" | "s_endpgm_saved" | "s_endpgm_ordered_ps_done" | "s_code_end")
                    || name.starts_with("s_cbranch") && enc == Encoding::Sopp
                    || name == "s_branch"
                {
                    continue;
                }
                if interpreted(enc, op) {
                    kept.push(op);
                }
            }
            out.insert(enc, kept);
        }
        out
    })
}

fn interpreted(enc: Encoding, op: u16) -> bool {
    for seed in 0..24u64 {
        let mut g = Gen::new(seed.wrapping_mul(31).wrapping_add(u64::from(op)), seed & 1 == 1);
        let Some(inst) = g.encode(enc, op) else {
            continue;
        };
        let mut words = inst;
        words.push(S_ENDPGM);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let Ok(program) = Program::new(&code, g.wave64) else {
            continue;
        };
        let mut host = Hashed;
        let mut m = Machine::new(&program, g.wave(), &mut host);
        m.limit = 16;
        match m.run() {
            Err(Trap::Unsupported { .. }) => {}
            _ => return true,
        }
    }
    false
}

struct Hashed;

fn hashed(addr: u64) -> u8 {
    let z = addr.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    ((z ^ z >> 29) >> 56) as u8
}

impl Host for Hashed {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        for (k, b) in out.iter_mut().enumerate() {
            *b = hashed(addr.wrapping_add(k as u64));
        }
        true
    }
}

struct Gen {
    rng: Rng,
    wave64: bool,
    pc: u8,
    vgprs: u16,
    items: Vec<Item>,
    indexed: Vec<usize>,
}

enum Item {
    Inst(Vec<u32>),
    Branch { op: u32, to: usize },
    Call { dst: u8, to: usize },
    FarAdd { reg: u8, getpc: usize, to: usize, extra: i32 },
    Less { words: Vec<u32>, value: u32, to: usize },
}

pub(super) struct Case {
    pub code: Vec<u8>,
    pub wave64: bool,
    pub full: bool,
    pub vgprs: u16,
    pub exec: u64,
    seed: u64,
    indexed: Vec<usize>,
}

impl Gen {
    fn new(seed: u64, wave64: bool) -> Self {
        let mut rng = Rng::new(seed);
        let pc = if rng.chance(50) { 90 } else { 2 * rng.below(52) as u8 };
        let vgprs = if wave64 && rng.chance(25) { rng.pick(&[32, 64]) } else { 256 };
        Self { rng, wave64, pc, vgprs, items: Vec::new(), indexed: Vec::new() }
    }

    fn wave(&mut self) -> Wave {
        let mut w = Wave::new(1 << 16);
        let mut init = Rng::new(self.rng.next());
        for s in &mut w.s[..106] {
            *s = if init.chance(30) { init.below(64) as u32 } else { 0x4000_0000 | init.word() >> 2 };
        }
        w.s[106] = init.word();
        w.s[107] = init.word();
        w.s[124] = if init.chance(50) { init.below(64) as u32 } else { init.word() };
        w.s[usize::from(EXEC)] = u32::MAX;
        w.s[usize::from(EXEC) + 1] = if self.wave64 { u32::MAX } else { 0 };
        w.scc = init.chance(50);
        for reg in &mut w.v[..64] {
            let small = init.chance(30);
            for value in &mut reg[..64] {
                *value = if small { init.below(64) as u32 } else { 0x4000_0000 | init.word() >> 2 };
            }
        }
        w
    }

    fn hot_sgpr(&mut self) -> u8 {
        let pc = self.pc;
        let hot = [pc, pc + 1, pc, pc + 1, 92, 93, 94, 95, 4, 5, 6, 7, 8, 0, 1, 106, 107, 124, 126, 127, 125];
        self.rng.pick(&hot)
    }

    fn sdst(&mut self) -> u8 {
        loop {
            let r = if self.rng.chance(70) { self.hot_sgpr() } else { self.rng.below(128) as u8 };
            if !COUNTERS.contains(&r) && !(108..124).contains(&r) {
                return r;
            }
        }
    }

    fn literal(&mut self) -> u32 {
        match self.rng.below(6) {
            0 => 0xF000_0000,
            1 => self.rng.below(0x200) as u32 * 4,
            2 => u32::MAX,
            3 => 0x1000,
            4 => 0x3000_0000,
            _ => self.rng.word(),
        }
    }

    fn ssrc(&mut self, lit: &mut Option<u32>) -> u32 {
        match self.rng.below(100) {
            0..=44 => u32::from(self.hot_sgpr()),
            45..=56 => self.rng.below(106) as u32,
            57..=76 => 128 + self.rng.below(81) as u32,
            77..=81 => 240 + self.rng.below(9) as u32,
            82..=87 => self.rng.pick(&[251, 252, 253]),
            88 => 254,
            _ => {
                if lit.is_none() {
                    *lit = Some(self.literal());
                }
                255
            }
        }
    }

    fn hot_vgpr(&mut self) -> u8 {
        if self.vgprs < 256 && self.rng.chance(15) {
            return self.vgprs as u8 + self.rng.below(8) as u8;
        }
        if self.rng.chance(80) {
            self.rng.pick(&[0, 1, 2, 3, 4, 5, 8, 9, 10, 11, 20, 21, 30, 31, 32, 33, 34])
        } else {
            self.rng.below(64) as u8
        }
    }

    fn vsrc(&mut self, lit: &mut Option<u32>) -> u32 {
        if self.rng.chance(45) { 256 + u32::from(self.hot_vgpr()) } else { self.ssrc(lit) }
    }

    fn encode(&mut self, enc: Encoding, op: u16) -> Option<Vec<u32>> {
        let op = u32::from(op);
        let mut lit = None;
        let mut words = match enc {
            Encoding::Sop2 => {
                let (a, b) = (self.ssrc(&mut lit), self.ssrc(&mut lit));
                let d = u32::from(self.sdst());
                vec![0x8000_0000 | op << 23 | d << 16 | b << 8 | a]
            }
            Encoding::Sop1 => {
                let a = self.ssrc(&mut lit);
                let d = u32::from(self.sdst());
                vec![0xBE80_0000 | d << 16 | op << 8 | a]
            }
            Encoding::Sopc => {
                let (a, b) = (self.ssrc(&mut lit), self.ssrc(&mut lit));
                vec![0xBF00_0000 | op << 16 | b << 8 | a]
            }
            Encoding::Sopk => {
                let name = Instruction::new(0, enc, op as u16, Vec::new()).name()?;
                if name == "s_call_b64" {
                    return None;
                }
                let d = u32::from(self.sdst());
                let imm = if self.rng.chance(50) { self.rng.below(64) as u32 } else { self.rng.word() & 0xFFFF };
                let mut w = vec![0xB000_0000 | op << 23 | d << 16 | imm];
                if name == "s_setreg_imm32_b32" {
                    w.push(self.rng.word() & 0xC);
                }
                w
            }
            Encoding::Sopp => {
                let name = Instruction::new(0, enc, op as u16, Vec::new()).name()?;
                let imm = match name {
                    "s_sendmsg" | "s_sendmsghalt" => self.rng.below(16) as u32,
                    "s_denorm_mode" | "s_round_mode" => 0xC,
                    _ => self.rng.below(16) as u32,
                };
                vec![0xBF80_0000 | op << 16 | imm]
            }
            Encoding::Smem => {
                let base = u32::from(match self.rng.below(4) {
                    0 | 1 => self.pc,
                    2 => 92,
                    _ => 2 * self.rng.below(52) as u8,
                } & !1);
                let data = u32::from(self.sdst() & !1);
                let soffset = if self.rng.chance(70) { 125 } else { u32::from(self.hot_sgpr()) };
                let offset = 4 * self.rng.below(64) as u32;
                vec![0xF400_0000 | op << 18 | data << 6 | base >> 1, soffset << 25 | offset]
            }
            Encoding::Vop2 if op >= 0x3E => return None,
            Encoding::Vop1 | Encoding::Vop2 | Encoding::Vopc => {
                let (top, d) = match enc {
                    Encoding::Vop1 => (0x3F << 25 | op << 9, u32::from(self.hot_vgpr()) << 17),
                    Encoding::Vop2 => (op << 25, u32::from(self.hot_vgpr()) << 17),
                    _ => (0x3E << 25 | op << 17, 0),
                };
                let v1 = u32::from(self.hot_vgpr()) << 9;
                let w0 = top | d | if enc == Encoding::Vop1 { 0 } else { v1 };
                match self.rng.below(100) {
                    0..=11 => {
                        let src0 = if self.rng.chance(60) { u32::from(self.hot_vgpr()) } else { u32::from(self.hot_sgpr()) | 1 << 23 };
                        let mut ext = src0
                            | (self.rng.below(7) as u32) << 8
                            | (self.rng.below(3) as u32) << 11
                            | (self.rng.below(7) as u32) << 16
                            | (self.rng.below(7) as u32) << 24;
                        if self.rng.chance(20) {
                            ext |= 1 << 31;
                        }
                        if enc == Encoding::Vopc {
                            ext &= !(0xFF << 8);
                            if self.rng.chance(50) {
                                ext |= 1 << 15 | u32::from(self.sdst() & 0x7F) << 8;
                            }
                        }
                        vec![w0 | 0xF9, ext]
                    }
                    12..=21 => {
                        let ctrl = self.rng.pick(&[0x00, 0x1B, 0xE4, 0x101, 0x111, 0x121, 0x130, 0x138, 0x141, 0x142, 0x143, 0x150, 0x160]);
                        let ext = u32::from(self.hot_vgpr())
                            | ctrl << 8
                            | (self.rng.below(2) as u32) << 18
                            | (self.rng.below(2) as u32) << 19
                            | (self.rng.below(16) as u32) << 24
                            | (self.rng.below(16) as u32) << 28;
                        vec![w0 | 0xFA, ext]
                    }
                    22..=25 => {
                        let ext = u32::from(self.hot_vgpr()) | (self.rng.word() & 0xFF_FFFF) << 8;
                        vec![w0 | self.rng.pick(&[0xE9, 0xEA]), ext]
                    }
                    _ => {
                        let src0 = self.vsrc(&mut lit);
                        vec![w0 | src0]
                    }
                }
            }
            Encoding::Vop3 => {
                let (a, b, c) = (self.vsrc(&mut lit), self.vsrc(&mut lit), self.vsrc(&mut lit));
                let name = Instruction::new(0, enc, op as u16, Vec::new()).name()?;
                let compare = op < 0x100;
                let d = if compare || name.starts_with("v_readlane") || name.starts_with("v_readfirstlane") {
                    u32::from(self.sdst())
                } else {
                    u32::from(self.hot_vgpr())
                };
                let mods = if self.rng.chance(15) { self.rng.word() & 0x7F00 } else { 0 };
                let sdst = u32::from(self.sdst()) << 8;
                let vop3b = matches!(name, "v_add_co_u32" | "v_sub_co_u32" | "v_subrev_co_u32" | "v_add_co_ci_u32" | "v_sub_co_ci_u32" | "v_subrev_co_ci_u32" | "v_div_scale_f32" | "v_div_scale_f64" | "v_mad_u64_u32" | "v_mad_i64_i32");
                let w0 = 0xD400_0000 | op << 16 | d | if vop3b { sdst } else { mods };
                let neg = if self.rng.chance(10) { (self.rng.below(8) as u32) << 29 } else { 0 };
                vec![w0, neg | c << 18 | b << 9 | a]
            }
            Encoding::Vop3p => {
                let (a, b, c) = (self.vsrc(&mut lit), self.vsrc(&mut lit), self.vsrc(&mut lit));
                let d = u32::from(self.hot_vgpr());
                let mods = self.rng.word() & 0x4000 | 0x4000;
                vec![0xCC00_0000 | op << 16 | mods | d, 3 << 27 | c << 18 | b << 9 | a]
            }
            Encoding::Vintrp => {
                let d = u32::from(self.hot_vgpr());
                let src = if op == 2 { self.rng.below(3) as u32 } else { u32::from(self.hot_vgpr()) };
                vec![0xC800_0000 | d << 18 | op << 16 | (self.rng.below(4) as u32) << 10 | (self.rng.below(4) as u32) << 8 | src]
            }
            Encoding::Ds => {
                let (addr, d0, d1, dst) = (self.hot_vgpr(), self.hot_vgpr(), self.hot_vgpr(), self.hot_vgpr());
                let offs = if self.rng.chance(50) { 0 } else { self.rng.word() & 0xFFFF };
                vec![0xD800_0000 | op << 18 | offs, u32::from(dst) << 24 | u32::from(d1) << 16 | u32::from(d0) << 8 | u32::from(addr)]
            }
            Encoding::Mubuf | Encoding::Mtbuf => {
                let srsrc = u32::from(self.rng.pick(&[4u8, 16, 20, self.pc & !3, 92])) >> 2;
                let soffset = if self.rng.chance(60) { 128 } else { u32::from(self.hot_sgpr()) };
                let flags = self.rng.word() & 0x7000; // offen, idxen, glc
                let offset = self.rng.below(0x200) as u32 * 4;
                let tfe = if self.rng.chance(10) { 1 << 23 } else { 0 };
                let (vaddr, vdata) = (u32::from(self.hot_vgpr()), u32::from(self.hot_vgpr()));
                let w1 = soffset << 24 | tfe | srsrc << 16 | vdata << 8 | vaddr;
                if enc == Encoding::Mubuf {
                    vec![0xE000_0000 | (op & 0x7F) << 18 | (op >> 7) << 25 | flags | offset, w1]
                } else {
                    let format = self.rng.pick(&[1u32, 4, 7, 14, 20, 22, 74, 77]);
                    vec![0xE800_0000 | format << 19 | (op & 7) << 16 | flags | offset, w1 | (op >> 3 & 1) << 21]
                }
            }
            Encoding::Mimg => {
                let dmask = 1 + self.rng.below(15) as u32;
                let srsrc = u32::from(self.rng.pick(&[4u8, 16, 24, self.pc & !3])) >> 2;
                let flags = if self.rng.chance(10) { self.rng.word() & 0x3_2000 } else { 0 };
                let (vaddr, vdata) = (u32::from(self.hot_vgpr()), u32::from(self.hot_vgpr()));
                vec![
                    0xF000_0000 | (op & 0x7F) << 18 | (op >> 7) | (self.rng.below(3) as u32) << 3 | dmask << 8 | flags,
                    (self.rng.below(4) as u32) << 21 | srsrc << 16 | vdata << 8 | vaddr,
                ]
            }
            Encoding::Flat | Encoding::Global | Encoding::Scratch => {
                let seg = match enc {
                    Encoding::Flat => 0,
                    Encoding::Scratch => 1,
                    _ => 2,
                };
                let saddr = if self.rng.chance(60) { 125 } else { u32::from(self.rng.pick(&[self.pc, 92, 4, 16])) };
                let glc = if self.rng.chance(50) { 1 << 16 } else { 0 };
                let offset = self.rng.below(0x100) as u32 * 4;
                let (addr, data, dst) = (self.hot_vgpr() & !1, self.hot_vgpr(), self.hot_vgpr());
                vec![
                    0xDC00_0000 | op << 18 | glc | seg << 14 | offset,
                    u32::from(dst) << 24 | saddr << 16 | u32::from(data) << 8 | u32::from(addr),
                ]
            }
            Encoding::Exp => {
                let target = self.rng.pick(&[0u32, 1, 7, 9, 12, 13, 32, 33]);
                let en = 1 + self.rng.below(15) as u32;
                let srcs = (0..4).fold(0u32, |a, k| a | u32::from(self.hot_vgpr()) << (8 * k));
                vec![0xF800_0000 | (self.rng.below(2) as u32) << 11 | target << 4 | en, srcs]
            }
        };
        if let Some(l) = lit {
            words.push(l);
        }
        let mut probe = words.clone();
        probe.push(S_ENDPGM);
        let code: Vec<u8> = probe.iter().flat_map(|w| w.to_le_bytes()).collect();
        let list = decode(&code).ok()?;
        (list.first()?.words.len() == words.len() && list.first()?.name().is_some()).then_some(words)
    }

    fn random_inst(&mut self) -> Option<Vec<u32>> {
        let classes: [(Encoding, u64); 19] = [
            (Encoding::Sop2, 14),
            (Encoding::Sop1, 10),
            (Encoding::Sopc, 6),
            (Encoding::Sopk, 4),
            (Encoding::Sopp, 2),
            (Encoding::Smem, 5),
            (Encoding::Vop1, 10),
            (Encoding::Vop2, 12),
            (Encoding::Vopc, 6),
            (Encoding::Vop3, 12),
            (Encoding::Vop3p, 2),
            (Encoding::Vintrp, 1),
            (Encoding::Ds, 4),
            (Encoding::Mubuf, 4),
            (Encoding::Mtbuf, 1),
            (Encoding::Mimg, 2),
            (Encoding::Flat, 1),
            (Encoding::Global, 3),
            (Encoding::Scratch, 1),
        ];
        let total: u64 = classes.iter().map(|c| c.1).sum();
        let mut x = self.rng.below(total);
        let enc = classes
            .iter()
            .find(|c| {
                if x < c.1 {
                    true
                } else {
                    x -= c.1;
                    false
                }
            })
            .map_or(Encoding::Sop2, |c| c.0);
        let ops = opcodes().get(&enc)?;
        if ops.is_empty() {
            return None;
        }
        let op = self.rng.pick(ops);
        self.encode(enc, op)
    }

    fn push(&mut self, words: Vec<u32>) {
        self.items.push(Item::Inst(words));
    }

    fn asm(name: &str, dst: Option<crate::harness::asm::Arg>, src: &[crate::harness::asm::Arg]) -> Vec<u32> {
        thread_local! {
            static MADE: std::cell::RefCell<HashMap<String, Vec<u32>>> = std::cell::RefCell::new(HashMap::new());
        }
        let key = format!("{name} {dst:?} {src:?}");
        MADE.with(|m| {
            m.borrow_mut()
                .entry(key)
                .or_insert_with(|| crate::harness::asm::assemble(name, dst, src, Default::default()).unwrap_or_else(|| panic!("{name}")))
                .clone()
        })
    }

    fn sink(&mut self) {
        use crate::harness::asm::Arg::{Code, Lit, S, V};
        let at = self.rng.below(16) as u32 * 4;
        match self.rng.below(10) {
            0..=3 => {
                let s = self.hot_sgpr();
                self.push(Self::asm("v_mov_b32", Some(V(1)), &[S(s)]));
                self.push(Self::asm("v_mov_b32", Some(V(20)), &[Lit(at)]));
                self.push(Self::asm("ds_write_b32", None, &[V(20), V(1)]));
            }
            4..=6 => {
                let v = self.hot_vgpr();
                self.push(Self::asm("v_mov_b32", Some(V(20)), &[Lit(at)]));
                self.push(Self::asm("ds_write_b32", None, &[V(20), V(v)]));
            }
            7 => {
                let v = self.hot_vgpr();
                let target = self.rng.pick(&[0u32, 12, 32]);
                self.push(vec![0xF800_0001 | target << 4, u32::from(v)]);
            }
            8 => {
                let s = self.hot_sgpr();
                self.push(Self::asm("s_mov_b32", Some(S(124)), &[S(s)]));
                let imm = self.rng.below(4) as u32;
                self.push(vec![0xBF90_0000 | imm]);
            }
            _ => {
                let v = self.hot_vgpr();
                self.push(Self::asm("v_mov_b32", Some(V(10)), &[Lit(0x8000_0000 | at)]));
                self.push(Self::asm("v_mov_b32", Some(V(11)), &[Code(130)]));
                self.push(vec![0xDC70_8000, 0x007D_000A | u32::from(v) << 8]);
            }
        }
    }

    fn code_load(&mut self) {
        use crate::harness::asm::Arg::{Code, Lit, S, V};
        let pair = self.rng.pick(&[self.pc, self.pc, 92, 94]);
        let pc = u32::from(pair);
        let signed = 4 * (self.rng.below(20) as i32 - 4);
        let at = self.rng.below(16) as u32 * 4;
        match self.rng.below(5) {
            0 | 1 => {
                self.push(vec![0xF400_0780 | pc >> 1, 0xFA00_0000 | signed as u32 & 0x1F_FFFF]);
                self.push(Self::asm("v_mov_b32", Some(V(1)), &[S(30)]));
            }
            2 => {
                if self.rng.chance(60) {
                    self.push(Self::asm("v_mov_b32", Some(V(8)), &[S(pair)]));
                    self.push(Self::asm("v_mov_b32", Some(V(9)), &[S(pair + 1)]));
                }
                let (op, last) = self.rng.pick(&[(12u32, 1u8), (12, 1), (13, 2), (14, 4)]);
                self.push(vec![0xDC00_8000 | op << 18 | signed as u32 & 0xFFF, 0x017D_0008]);
                if last > 1 {
                    self.push(Self::asm("v_mov_b32", Some(V(1)), &[V(last)]));
                }
            }
            3 => {
                self.push(Self::asm("s_mov_b64", Some(S(24)), &[S(pair)]));
                match self.rng.below(3) {
                    0 => self.push(Self::asm("s_mov_b32", Some(S(26)), &[Lit(0x1000)])),
                    1 => self.push(Self::asm("s_mov_b32", Some(S(26)), &[Lit(u32::MAX)])),
                    _ => {
                        let s = 40 + self.rng.below(20) as u8;
                        self.push(Self::asm("s_or_b32", Some(S(26)), &[S(s), Lit(0xFFFF_FFFC)]));
                    }
                }
                self.push(Self::asm("s_mov_b32", Some(S(27)), &[Lit(0)]));
                self.push(vec![0xF420_078C, 0xFA00_0000 | signed as u32 & 0x1F_FFFF]);
                self.push(Self::asm("v_mov_b32", Some(V(1)), &[S(30)]));
            }
            _ => {
                let (records, mode) = match self.rng.below(6) {
                    0 => (0x1000u32, 3u32),
                    1 => (u32::MAX, 3),
                    2 => (8, 3),
                    3 => (8, 1),
                    4 => (8, 2),
                    _ => (0x1000, 0),
                };
                self.push(Self::asm("s_mov_b64", Some(S(24)), &[S(pair)]));
                self.push(Self::asm("s_mov_b32", Some(S(26)), &[Lit(records)]));
                self.push(Self::asm("s_mov_b32", Some(S(27)), &[Lit(mode << 28)]));
                let (offen, soffset) = match self.rng.below(5) {
                    0 => (0, 0x80),
                    1 => {
                        let mask = self.rng.pick(&[0x3Cu32, 0xFC, 0x1FC]);
                        self.push(Self::asm("v_and_b32", Some(V(2)), &[Lit(mask), V(5)]));
                        (1, 0x80)
                    }
                    2 => {
                        let soff = self.rng.below(16) as u32 * 4;
                        self.push(Self::asm("s_mov_b32", Some(S(28)), &[Lit(soff)]));
                        (0, 28)
                    }
                    3 => {
                        let soff = 0u32.wrapping_sub(4 + 4 * self.rng.below(4) as u32);
                        self.push(Self::asm("s_mov_b32", Some(S(28)), &[Lit(soff)]));
                        (0, 28)
                    }
                    _ => {
                        self.push(Self::asm("v_and_b32", Some(V(2)), &[Lit(0xC), V(5)]));
                        self.push(Self::asm("v_sub_nc_u32", Some(V(2)), &[Code(128), V(2)]));
                        (1, 0x80)
                    }
                };
                let forms = [(12u32, 1u8), (12, 1), (13, 2), (15, 3), (14, 4)];
                let (op, dwords) = self.rng.pick(&forms);
                let imm = signed.max(0) as u32;
                let w1 = soffset << 24 | 0x0006_0100 | offen << 1;
                self.push(vec![0xE000_0000 | op << 18 | offen << 12 | imm, w1]);
                for r in 2..=dwords {
                    self.push(Self::asm("v_xor_b32", Some(V(1)), &[V(r), V(1)]));
                }
            }
        }
        self.push(Self::asm("v_mov_b32", Some(V(20)), &[Lit(at)]));
        self.push(Self::asm("ds_write_b32", None, &[V(20), V(1)]));
    }

    fn indexed_code_load(&mut self) {
        use crate::harness::asm::Arg::{Code, Lit, S, V};
        let pair = self.rng.pick(&[self.pc, self.pc, self.pc, 92, 94]);
        let mut src = V(self.rng.pick(&[0u8, 1, 5, 12]));
        if self.rng.chance(30) {
            let k = Code(self.rng.pick(&[128u16, 132, 144]));
            self.push(Self::asm("v_sub_nc_u32", Some(V(14)), &[k, src]));
            src = V(14);
        }
        let shift = |g: &mut Self| Code(128 + g.rng.pick(&[0u16, 1, 2, 2, 3]));
        let w = match self.rng.below(13) {
            0 => vec![Self::asm("v_and_b32", Some(V(12)), &[Lit(self.rng.pick(&[0x7C, 0xF0, 0xF8, 0xFC, 0xFF, 0x100, 0x1FC])), src])],
            1 => vec![Self::asm("v_min_u32", Some(V(12)), &[Lit(self.rng.pick(&[60, 124, 200, 228, 248, 252, 256])), src])],
            2 => {
                let width = 4 + self.rng.below(4) as u16;
                let s = shift(self);
                vec![
                    Self::vop3("v_bfe_u32", 12, 0, [Self::operand(src), 128 + self.rng.below(24) as u32, 128 + u32::from(width)]),
                    Self::asm("v_lshlrev_b32", Some(V(12)), &[s, V(12)]),
                ]
            }
            3 => {
                let width = 3 + self.rng.below(4) as u32;
                vec![
                    Self::vop3("v_bfe_u32", 12, 0, [Self::operand(src), 128 + self.rng.below(24) as u32, 128 + width]),
                    Self::asm("v_mul_u32_u24", Some(V(12)), &[Lit(self.rng.pick(&[4, 8, 9, 12, 16, 36, 0x1_0004, 0x100_0004])), V(12)]),
                ]
            }
            4 => {
                let s = shift(self);
                vec![
                    Self::asm("v_and_b32", Some(V(12)), &[Lit(self.rng.pick(&[0x0F, 0x1F, 0x3F, 0x40, 0x7F])), src]),
                    Self::asm("v_lshlrev_b32", Some(V(12)), &[s, V(12)]),
                ]
            }
            5 => vec![Self::asm("v_lshrrev_b32", Some(V(12)), &[Code(128 + self.rng.pick(&[23u16, 24, 25, 26])), src])],
            6 => vec![
                Self::asm("v_min_u32", Some(V(12)), &[Lit(self.rng.pick(&[15, 31, 63, 64])), src]),
                Self::asm("v_mul_u32_u24", Some(V(12)), &[Lit(self.rng.pick(&[2, 4, 5])), V(12)]),
            ],
            7 => vec![Self::asm("v_min_i32", Some(V(12)), &[Lit(self.rng.pick(&[60, 200, 252])), src])],
            8 => vec![Self::vop3("v_bfe_i32", 12, 0, [Self::operand(src), 128 + self.rng.below(24) as u32, 128 + 4 + self.rng.below(5) as u32])],
            9 => vec![Self::asm("v_mul_i32_i24", Some(V(12)), &[Lit(self.rng.pick(&[4, 8])), src])],
            10 | 11 => vec![
                Self::asm("v_and_b32", Some(V(12)), &[Lit(self.rng.pick(&[0x3C, 0x7C, 0xF0, 0xFC])), src]),
                Self::asm("v_min_u32", Some(V(14)), &[Lit(self.rng.pick(&[4, 60, 128, 132])), V(self.rng.pick(&[1u8, 5]))]),
                Self::asm(if self.rng.chance(75) { "v_add_nc_u32" } else { "v_sub_nc_u32" }, Some(V(12)), &[V(12), V(14)]),
            ],
            _ => vec![Self::asm("v_mul_u32_u24", Some(V(12)), &[Lit(self.rng.pick(&[4, 8])), src])],
        };
        for i in w {
            self.push(i);
        }
        self.push(Self::asm("v_mov_b32", Some(V(13)), &[Code(128)]));
        self.push(Self::vop3("v_add_co_u32", 8, 106, [u32::from(pair), 256 + 12, 128]));
        self.push(Self::asm("v_add_co_ci_u32", Some(V(9)), &[S(pair + 1), V(13)]));
        let (op, last) = self.rng.pick(&[(12u32, 1u8), (12, 1), (13, 2), (14, 4)]);
        self.indexed.push(self.items.len());
        self.push(vec![0xDC00_8000 | op << 18, 0x017D_0008]);
        let at = self.rng.below(16) as u32 * 4;
        self.push(Self::asm("v_mov_b32", Some(V(20)), &[Lit(at)]));
        self.push(Self::asm("ds_write_b32", None, &[V(20), V(last)]));
    }

    fn inline64_index_load(&mut self) {
        use crate::harness::asm::Arg::{Code, Lit, S, V};
        let c = Code(if self.rng.chance(50) { 248 } else { self.rng.pick(&[240u16, 241, 242, 243, 244, 245, 246, 247, 135, 200]) });
        let other = Code(self.rng.pick(&[128u16, 193, 242, 248]));
        let scc = |g: &mut Self| Self::asm("s_cmp_eq_u32", None, &[Code(128), Code(g.rng.pick(&[128u16, 129]))]);
        match self.rng.below(3) {
            0 => self.push(Self::asm("s_mov_b64", Some(S(4)), &[c])),
            1 => {
                let compare = scc(self);
                self.push(compare);
                let (a, b) = if self.rng.chance(50) { (c, other) } else { (other, c) };
                self.push(Self::asm("s_cselect_b64", Some(S(4)), &[a, b]));
            }
            _ => {
                self.push(Self::asm("s_mov_b64", Some(S(4)), &[other]));
                let compare = scc(self);
                self.push(compare);
                self.push(Self::asm("s_cmov_b64", Some(S(4)), &[c]));
            }
        }
        let word = self.rng.pick(&[4u8, 4, 5]);
        let shift = 22 + self.rng.below(8) as u16;
        self.push(Self::asm("s_lshr_b32", Some(S(6)), &[S(word), Code(128 + shift)]));
        self.push(Self::asm("s_lshl_b32", Some(S(6)), &[S(6), Code(130)]));
        let pair = self.rng.pick(&[self.pc, self.pc, 92]);
        self.push(Self::asm("s_add_u32", Some(S(94)), &[S(pair), S(6)]));
        self.push(Self::asm("s_addc_u32", Some(S(95)), &[S(pair + 1), Code(128)]));
        let off = 4 * self.rng.below(80) as u32;
        self.push(vec![0xF400_0780 | 94 >> 1, 0xFA00_0000 | off]); // s_load_dword s30, s[94:95], off
        self.push(Self::asm("v_mov_b32", Some(V(1)), &[S(30)]));
        let at = self.rng.below(16) as u32 * 4;
        self.push(Self::asm("v_mov_b32", Some(V(20)), &[Lit(at)]));
        self.push(Self::asm("ds_write_b32", None, &[V(20), V(1)]));
    }

    fn shared_vgpr_load(&mut self) {
        use crate::harness::asm::Arg::{Code, Lit, S, V};
        let r = if self.vgprs < 256 { self.vgprs as u8 + 2 * self.rng.below(4) as u8 } else { self.rng.pick(&[10u8, 40]) };
        let pair = self.rng.pick(&[self.pc, self.pc, 92]);
        let k = 4 * self.rng.below(0x80) as u32;
        let (reg, p) = (u32::from(r), u32::from(pair));
        let mask = Lit(self.rng.pick(&[0x3Cu32, 0x7C, 0xFC, 0x1FC]));
        let seen = match self.rng.below(4) {
            0 => {
                let index = 128 + self.rng.below(8) as u16;
                self.push(Self::asm("v_mov_b32", Some(V(r)), &[Code(index)]));
                self.push(Self::asm("v_mov_b32", Some(V(r + 1)), &[Code(128)]));
                let shift = self.rng.pick(&["v_lshlrev_b64", "v_lshlrev_b64", "v_lshrrev_b64"]);
                let by = 128 + self.rng.below(4) as u16;
                self.push(Self::asm(shift, Some(V(r)), &[Code(by), V(r)]));
                match self.rng.below(3) {
                    0 => self.push(vec![0xDC30_8000 | k, 1 << 24 | p << 16 | reg]), // global_load_dword v1, v{r}, s[pair:] offset:k
                    1 => {
                        self.push(Self::asm("v_mov_b32", Some(V(12)), &[V(r)]));
                        self.push(vec![0xDC30_8000 | k, 1 << 24 | p << 16 | 12]); // global_load_dword v1, v12, s[pair:] offset:k
                    }
                    _ => {
                        let lane = Code(128 + self.rng.pick(&[0u16, 32, 33]));
                        self.push(Self::asm("v_readlane_b32", Some(S(6)), &[V(r), lane]));
                        self.push(Self::asm("s_add_u32", Some(S(94)), &[S(pair), S(6)]));
                        self.push(Self::asm("s_addc_u32", Some(S(95)), &[S(pair + 1), Code(128)]));
                        self.push(vec![0xF400_0780 | 94 >> 1, 0xFA00_0000 | k]); // s_load_dword s30, s[94:95], k
                        self.push(Self::asm("v_mov_b32", Some(V(1)), &[S(30)]));
                    }
                }
                1
            }
            1 => {
                self.push(Self::asm("v_mov_b32", Some(V(r)), &[S(pair)]));
                self.push(Self::asm("v_mov_b32", Some(V(r + 1)), &[S(pair + 1)]));
                self.push(vec![0xDC30_8000 | k, reg << 24 | 0x007D_0000 | reg]); // global_load_dword v{r}, v[r:r+1], off offset:k
                r
            }
            2 => {
                self.push(Self::asm("s_mov_b64", Some(S(24)), &[S(pair)]));
                let records = self.rng.pick(&[0x1000u32, u32::MAX]);
                self.push(Self::asm("s_mov_b32", Some(S(26)), &[Lit(records)]));
                self.push(Self::asm("s_mov_b32", Some(S(27)), &[Lit(3 << 28)]));
                self.push(Self::asm("v_and_b32", Some(V(r)), &[mask, V(5)]));
                self.push(vec![0xE030_1000 | k, 0x8006_0000 | reg << 8 | reg]); // buffer_load_dword v{r}, v{r}, s[24:27], 0 offen offset:k
                r
            }
            _ => {
                self.push(Self::asm("v_and_b32", Some(V(r)), &[mask, V(5)]));
                self.push(vec![0xDC30_8000 | k, reg << 24 | p << 16 | reg]); // global_load_dword v{r}, v{r}, s[pair:] offset:k
                r
            }
        };
        let at = self.rng.below(16) as u32 * 4;
        self.push(Self::asm("v_mov_b32", Some(V(20)), &[Lit(at)]));
        self.push(Self::asm("ds_write_b32", None, &[V(20), V(seen)]));
    }

    fn carry_word_load(&mut self) {
        use crate::harness::asm::Arg::{Code, Lit, S, V};
        let j = 4 * (1 + self.rng.below(63) as u32);
        let c = 0x1_0000_0000u64.wrapping_sub(BASE & 0xFFFF_FFFF) as u32 - j;
        let getpc = self.items.len();
        self.push(vec![0xBEDE_1F00]); // s_getpc_b64 s[94:95]
        let add = Self::asm("s_add_u32", Some(S(94)), &[S(94), Lit(0)]);
        self.items.push(Item::Less { words: add, value: c - 4, to: getpc });
        self.push(Self::asm("s_addc_u32", Some(S(95)), &[S(95), Code(128)]));
        self.push(Self::vop3("v_mbcnt_lo_u32_b32", 13, 0, [193, 128, 0]));
        self.push(Self::vop3("v_mbcnt_hi_u32_b32", 13, 0, [193, 256 + 13, 0]));
        self.push(Self::asm("v_lshlrev_b32", Some(V(13)), &[Code(130), V(13)]));
        self.push(Self::asm("v_and_b32", Some(V(13)), &[Lit(0xFC), V(13)]));
        let w = self.rng.pick(&[10u8, 30, 106]);
        self.push(Self::vop3("v_add_co_u32", 8, w, [94, 256 + 13, 0]));
        let (lo, hi) = (S(w), S(w + 1));
        let mut cin = w;
        match self.rng.below(9) {
            0 => self.push(Self::asm("s_mov_b32", Some(hi), &[lo])),
            1 => self.push(Self::asm("s_mov_b32", Some(lo), &[hi])),
            2 => {
                self.push(Self::asm("s_mov_b32", Some(S(28)), &[lo]));
                self.push(Self::asm("s_mov_b32", Some(lo), &[hi]));
                self.push(Self::asm("s_mov_b32", Some(hi), &[S(28)]));
            }
            3 => {
                self.push(Self::asm("s_xor_b32", Some(lo), &[lo, hi]));
                self.push(Self::asm("s_xor_b32", Some(hi), &[hi, lo]));
                self.push(Self::asm("s_xor_b32", Some(lo), &[lo, hi]));
            }
            4 => {
                let b = Code(self.rng.pick(&[128u16, 129]));
                self.push(Self::asm("s_cmp_eq_u32", None, &[Code(128), b]));
                let (a, b) = if self.rng.chance(50) { (lo, hi) } else { (hi, lo) };
                let to = self.rng.pick(&[lo, hi]);
                self.push(Self::asm("s_cselect_b32", Some(to), &[a, b]));
            }
            5 => {
                let (from, to) = if self.rng.chance(50) { (lo, hi) } else { (hi, lo) };
                self.push(Self::asm("v_mov_b32", Some(V(2)), &[from]));
                self.push(Self::asm("v_readfirstlane_b32", Some(to), &[V(2)]));
            }
            6 => {
                self.push(Self::asm("s_mov_b64", Some(S(28)), &[lo]));
                cin = 28;
            }
            _ => {}
        }
        self.push(Self::asm("v_mov_b32", Some(V(6)), &[Code(128)]));
        self.push(Self::vop3("v_add_co_ci_u32", 9, 32, [95, 256 + 6, u32::from(cin)]));
        let mov = Self::asm("s_mov_b32", Some(S(21)), &[Lit(0)]);
        self.items.push(Item::Less { words: mov, value: c, to: usize::MAX });
        self.push(Self::vop3("v_sub_co_u32", 8, 32, [256 + 8, 21, 0]));
        self.push(Self::vop3("v_sub_co_ci_u32", 9, 34, [256 + 9, 256 + 6, 32]));
        self.push(vec![0xDC30_8000, 0x017D_0008]); // global_load_dword v1, v[8:9], off
        self.push(Self::asm("ds_write_b32", None, &[V(13), V(1)]));
    }

    fn narrowed_carry_load(&mut self) {
        use crate::harness::asm::Arg::{Code, Lit, S, V};
        let b = if self.wave64 { "b64" } else { "b32" };
        let (lo_name, hi_name) = self.rng.pick(&[
            ("v_add_co_u32", "v_add_co_ci_u32"),
            ("v_sub_co_u32", "v_sub_co_ci_u32"),
            ("v_subrev_co_u32", "v_subrev_co_ci_u32"),
        ]);
        let a: i32 = if self.rng.chance(75) { -4 } else { 4 };
        let sub = lo_name != "v_add_co_u32";
        let j = 4 * (1 + self.rng.below(8) as i32);
        let getpc = self.items.len();
        self.push(vec![0xBEDE_1F00]); // s_getpc_b64 s[94:95]
        let extra = if sub { j + a } else { j - a };
        self.items.push(Item::FarAdd {
            reg: 94,
            getpc,
            to: usize::MAX,
            extra,
        });
        self.push(Self::asm("s_addc_u32", Some(S(95)), &[S(95), Code(128)]));
        let inline = |c: i32| {
            if c < 0 {
                (192 - c) as u32
            } else {
                128 + c as u32
            }
        };
        let (low, high) = if self.rng.chance(50) {
            self.push(Self::asm(
                "v_mov_b32",
                Some(V(16)),
                &[Code(inline(a) as u16)],
            ));
            self.push(Self::asm(
                "v_mov_b32",
                Some(V(17)),
                &[Code(inline(a >> 31) as u16)],
            ));
            (256 + 16, 256 + 17)
        } else {
            (inline(a), inline(a >> 31))
        };
        let save = |g: &mut Self| g.push(Self::asm(&format!("s_mov_{b}"), Some(S(20)), &[S(126)]));
        match self.rng.below(7) {
            0 | 1 => {
                save(self);
                let mask = self.rng.pick(&[130u16, 194]);
                self.push(Self::asm(
                    &format!("s_mov_{b}"),
                    Some(S(126)),
                    &[Code(mask)],
                ));
            }
            2 => {
                let mask = self.rng.pick(&[130u16, 194]);
                self.push(Self::asm(
                    &format!("s_and_saveexec_{b}"),
                    Some(S(20)),
                    &[Code(mask)],
                ));
            }
            3 => {
                save(self);
                if self.wave64 {
                    let word = self.rng.pick(&[126u8, 127]);
                    self.push(Self::asm("s_mov_b32", Some(S(word)), &[Code(128)]));
                } else {
                    let half = Lit(0xFFFF_0000);
                    self.push(Self::asm("s_and_b32", Some(S(126)), &[S(126), half]));
                }
            }
            4 => {
                save(self);
                self.exec_op();
            }
            5 => save(self),
            _ => {
                save(self);
                self.push(Self::asm(&format!("s_mov_{b}"), Some(S(126)), &[Code(130)]));
                self.push(Self::asm(&format!("s_mov_{b}"), Some(S(126)), &[S(20)]));
            }
        }
        let carry = self.rng.pick(&[106u8, 10, 30]);
        let (s0, s1) = if lo_name == "v_subrev_co_u32" {
            (low, 94)
        } else {
            (94, low)
        };
        self.push(Self::vop3(lo_name, 8, carry, [s0, s1, 0]));
        match self.rng.below(3) {
            0 => self.push(Self::asm(&format!("s_mov_{b}"), Some(S(126)), &[S(20)])),
            1 => self.push(Self::asm(
                &format!("s_or_{b}"),
                Some(S(126)),
                &[S(126), S(20)],
            )),
            _ => self.push(Self::asm(&format!("s_mov_{b}"), Some(S(126)), &[Code(193)])),
        }
        let (h0, h1) = if lo_name == "v_subrev_co_u32" {
            (high, 95)
        } else {
            (95, high)
        };
        self.push(Self::vop3(hi_name, 9, 32, [h0, h1, u32::from(carry)]));
        if self.rng.chance(50) {
            self.push(Self::vop3("v_mbcnt_lo_u32_b32", 13, 0, [193, 128, 0]));
            self.push(Self::vop3("v_mbcnt_hi_u32_b32", 13, 0, [193, 256 + 13, 0]));
            self.push(Self::asm("v_lshlrev_b32", Some(V(13)), &[Code(130), V(13)]));
            self.push(Self::asm("v_and_b32", Some(V(13)), &[Lit(0xFC), V(13)]));
            self.push(vec![0xDC30_8000, 0x017D_0008]); // global_load_dword v1, v[8:9], off
            self.push(Self::asm("ds_write_b32", None, &[V(13), V(1)]));
        } else {
            let lane = Code(self.rng.pick(&[128u16, 128, 160]));
            self.push(Self::asm("v_readlane_b32", Some(S(8)), &[V(8), lane]));
            self.push(Self::asm("v_readlane_b32", Some(S(9)), &[V(9), lane]));
            self.push(vec![0xF400_0204, 0xFA00_0000]); // s_load_dword s8, s[8:9], 0
            self.push(Self::asm("v_mov_b32", Some(V(1)), &[S(8)]));
            let at = self.rng.below(16) as u32 * 4;
            self.push(Self::asm("v_mov_b32", Some(V(20)), &[Lit(at)]));
            self.push(Self::asm("ds_write_b32", None, &[V(20), V(1)]));
        }
    }

    fn special_pair_load(&mut self) {
        use crate::harness::asm::Arg::{Code, Lit, S, V};
        let src = S(self.rng.pick(&[125u8, 125, 124, 106, 126]));
        let pair = self.rng.pick(&[self.pc, self.pc, 92]);
        let (p, use_) = (u32::from(pair), self.rng.below(3));
        let d = if use_ == 0 {
            self.rng.pick(&[25u8, 26])
        } else {
            4
        };
        let scc = |g: &mut Self| {
            let b = Code(g.rng.pick(&[128u16, 128, 129]));
            g.push(Self::asm("s_cmp_eq_u32", None, &[Code(128), b]));
        };
        match self.rng.below(4) {
            0 => self.push(Self::asm("s_mov_b64", Some(S(d)), &[src])),
            1 => {
                scc(self);
                self.push(Self::asm("s_cmov_b64", Some(S(d)), &[src]));
            }
            2 => {
                scc(self);
                let (a, b) = if self.rng.chance(75) {
                    (src, Code(128))
                } else {
                    (Code(128), src)
                };
                self.push(Self::asm("s_cselect_b64", Some(S(d)), &[a, b]));
            }
            _ => {
                let by = Code(128 + self.rng.below(3) as u16);
                self.push(Self::asm("s_lshl_b64", Some(S(d)), &[src, by]));
            }
        }
        let word = 4 + self.rng.below(2) as u32;
        let off = if self.rng.chance(30) {
            0x1000
        } else {
            4 * self.rng.below(64) as u32
        };
        match use_ {
            0 => {
                self.push(Self::asm("s_mov_b64", Some(S(24)), &[S(pair)]));
                self.push(Self::asm("s_mov_b32", Some(S(27)), &[Lit(0)]));
                self.push(vec![0xF420_078C, 0xFA00_0000 | off]); // s_buffer_load_dword s30, s[24:27], off
            }
            1 => self.push(vec![0xF400_0780 | p >> 1, word << 25 | off]), // s_load_dword s30, s[pair:], s{word} offset:off
            _ => {
                let index = [S(word as u8), Code(130)];
                self.push(Self::asm("s_lshl_b32", Some(S(6)), &index));
                self.push(Self::asm("s_add_u32", Some(S(94)), &[S(pair), S(6)]));
                let high = [S(pair + 1), Code(128)];
                self.push(Self::asm("s_addc_u32", Some(S(95)), &high));
                self.push(vec![0xF400_0780 | 94 >> 1, 0xFA00_0000 | off]); // s_load_dword s30, s[94:95], off
            }
        }
        self.push(Self::asm("v_mov_b32", Some(V(1)), &[S(30)]));
        let at = self.rng.below(16) as u32 * 4;
        self.push(Self::asm("v_mov_b32", Some(V(20)), &[Lit(at)]));
        self.push(Self::asm("ds_write_b32", None, &[V(20), V(1)]));
    }

    fn flat_saddr_load(&mut self) {
        use crate::harness::asm::Arg::{Lit, S, V};
        let pair = self.rng.pick(&[self.pc, self.pc, 92]);
        if self.rng.chance(70) {
            self.push(Self::asm("v_mov_b32", Some(V(8)), &[S(pair)]));
            self.push(Self::asm("v_mov_b32", Some(V(9)), &[S(pair + 1)]));
        }
        let one = |g: &mut Self, pc_low: u64| {
            if g.rng.chance(pc_low) {
                return 8;
            }
            let k = g.rng.below(16) as u32 * 4;
            g.push(Self::asm("v_mov_b32", Some(V(2)), &[Lit(k)]));
            2u32
        };
        let (seg, saddr, addr) = match self.rng.below(6) {
            0 | 1 => (2u32, 127u32, one(self, 75)),
            2 => (2, 125, 8),
            3 => (2, u32::from(pair), one(self, 50)),
            4 => (2, 4, one(self, 0)),
            _ => (0, self.rng.pick(&[125u32, 127]), 8),
        };
        let signed = 4 * (self.rng.below(20) as i32 - 4);
        let offset = if seg == 0 {
            signed.max(0) as u32
        } else {
            signed as u32 & 0xFFF
        };
        let (op, last) = self.rng.pick(&[(12u32, 1u8), (12, 1), (13, 2), (14, 4)]);
        let w0 = 0xDC00_0000 | op << 18 | seg << 14 | offset;
        self.push(vec![w0, 0x0100_0000 | saddr << 16 | addr]);
        for r in 2..=last {
            self.push(Self::asm("v_xor_b32", Some(V(1)), &[V(r), V(1)]));
        }
        let at = self.rng.below(16) as u32 * 4;
        self.push(Self::asm("v_mov_b32", Some(V(20)), &[Lit(at)]));
        self.push(Self::asm("ds_write_b32", None, &[V(20), V(1)]));
    }

    fn operand(v: crate::harness::asm::Arg) -> u32 {
        match v {
            crate::harness::asm::Arg::V(r) => 256 + u32::from(r),
            _ => unreachable!(),
        }
    }

    fn vop3(name: &str, vdst: u8, sdst: u8, src: [u32; 3]) -> Vec<u32> {
        static OPS: OnceLock<HashMap<&'static str, u16>> = OnceLock::new();
        let ops = OPS.get_or_init(|| {
            (0..0x400u16).filter_map(|op| Some((Instruction::new(0, Encoding::Vop3, op, Vec::new()).name()?, op))).collect()
        });
        let op = *ops.get(name).unwrap_or_else(|| panic!("{name}"));
        vec![0xD400_0000 | u32::from(op) << 16 | u32::from(sdst) << 8 | u32::from(vdst), src[2] << 18 | src[1] << 9 | src[0]]
    }

    fn small(&mut self, lit: &mut Option<u32>) -> u32 {
        match self.rng.below(4) {
            0 => 128 + self.rng.below(17) as u32,
            1 => 193 + self.rng.below(4) as u32,
            _ => {
                *lit = Some((4 * (self.rng.below(48) as i32 - 16)) as u32);
                255
            }
        }
    }

    fn pointer_op(&mut self) {
        use crate::harness::asm::Arg::{Code, Lit, S, V};
        let p = self.pc;
        let lo = self.rng.pick(&[p, p, 92, 94]);
        let other = self.rng.pick(&[p, 92, 94]);
        let idx = self.rng.pick(&[4u8, 5, 100, 101, 6]);
        let mut lit = None;
        let k = self.small(&mut lit);
        let kv = |l: Option<u32>, k: u32| -> crate::harness::asm::Arg { if k == 255 { Lit(l.unwrap_or(0)) } else { Code(k as u16) } };
        let karg = kv(lit, k);
        let w = match self.rng.below(22) {
            0 => vec![Self::asm("s_add_u32", Some(S(lo)), &[S(lo), karg])],
            1 => vec![Self::asm("s_addc_u32", Some(S(lo + 1)), &[S(lo + 1), Code(self.rng.pick(&[128u16, 128, 193]))])],
            2 => vec![Self::asm("s_sub_u32", Some(S(lo)), &[S(lo), karg])],
            3 => vec![Self::asm("s_subb_u32", Some(S(lo + 1)), &[S(lo + 1), Code(128)])],
            4 => vec![Self::asm("s_mov_b64", Some(S(lo)), &[S(other)])],
            5 => vec![Self::asm("s_mov_b32", Some(S(self.rng.pick(&[lo, lo + 1]))), &[S(self.rng.pick(&[other, other + 1]))])],
            6 => vec![
                Self::asm("s_add_u32", Some(S(lo)), &[S(other), S(idx)]),
                Self::asm("s_addc_u32", Some(S(lo + 1)), &[S(other + 1), Code(128)]),
            ],
            7 => vec![Self::asm(self.rng.pick(&["s_lshl_b32", "s_and_b32", "s_lshr_b32"]), Some(S(idx)), &[S(self.rng.pick(&[idx, 100, 101])), Code(128 + self.rng.below(8) as u16)])],
            8 => vec![Self::asm("v_mov_b32", Some(V(8)), &[S(lo)]), Self::asm("v_mov_b32", Some(V(9)), &[S(lo + 1)])],
            9 => {
                let a = self.rng.pick(&[V(8), S(lo)]);
                let b = self.rng.pick(&[V(0), V(1), V(12)]);
                vec![
                    Self::asm("v_add_co_u32", Some(V(8)), &[a, b]),
                    Self::asm("v_add_co_ci_u32", Some(V(9)), &[self.rng.pick(&[Code(128), S(lo + 1)]), V(9)]),
                ]
            }
            10 => vec![Self::vop3("v_add_co_u32", 8, self.rng.pick(&[106u8, lo, lo + 1, 125]), [256 + u32::from(self.rng.pick(&[0u8, 1, 12])), self.rng.pick(&[132, 136, 256 + 8]), 128])],
            11 => vec![Self::asm("v_readfirstlane_b32", Some(S(lo)), &[V(self.rng.pick(&[8, 9]))])],
            12 => {
                let lane = self.rng.pick(&[Code(128), Code(129), Code(160), S(idx)]);
                vec![Self::asm("v_readlane_b32", Some(S(self.rng.pick(&[lo, lo + 1]))), &[V(self.rng.pick(&[8, 9])), lane])]
            }
            13 => vec![Self::asm(self.rng.pick(&["v_lshlrev_b32", "v_and_b32", "v_lshrrev_b32"]), Some(V(self.rng.pick(&[0, 1, 12]))), &[Code(128 + self.rng.below(8) as u16), V(self.rng.pick(&[0, 1, 2, 12]))])],
            14 => vec![Self::asm("v_cndmask_b32", Some(V(8)), &[V(8), V(10)])],
            15 => vec![Self::asm("s_cselect_b32", Some(S(lo)), &[S(lo), S(other)])],
            16 => vec![
                Self::asm("v_fract_f32", Some(V(12)), &[V(self.rng.pick(&[12, 13]))]),
                Self::asm("v_mul_f32", Some(V(12)), &[Lit(self.rng.pick(&[0x4180_0000u32, 0x4100_0000, 0x8000_0000, 0x7F80_0000])), V(12)]),
                Self::asm("v_cvt_u32_f32", Some(V(12)), &[V(12)]),
            ],
            17 => vec![Self::asm("v_writelane_b32", Some(V(self.rng.pick(&[8, 9]))), &[S(self.rng.pick(&[lo, lo + 1, 5])), Code(128 + self.rng.below(4) as u16)])],
            18 => vec![Self::asm("v_lshlrev_b64", Some(V(8)), &[Code(128 + self.rng.below(4) as u16), V(self.rng.pick(&[0, 8, 12]))])],
            19 => vec![Self::asm("s_lshl_b64", Some(S(lo)), &[S(self.rng.pick(&[lo, 4])), Code(128 + self.rng.below(4) as u16)])],
            20 => vec![Self::asm("v_add_nc_u32", Some(V(8)), &[S(lo), V(self.rng.pick(&[0, 1, 12]))])],
            _ => vec![Self::asm("v_mov_b32", Some(V(self.rng.pick(&[8, 9, 10, 11]))), &[S(self.rng.pick(&[lo, lo + 1, other, 4]))])],
        };
        for i in w {
            self.push(i);
        }
    }

    fn exec_op(&mut self) {
        use crate::harness::asm::Arg::{Code, S, V};
        use crate::harness::asm::{Mods, assemble};
        let exec = if self.wave64 { "b64" } else { "b32" };
        let saved = self.rng.pick(&[20u8, 22, 12, 106]);
        let src = self.rng.pick(&[S(20), S(22), S(12), S(106), Code(128), Code(193), Code(129), S(126)]);
        let w = match self.rng.below(12) {
            0 => vec![Self::asm(&format!("s_and_saveexec_{exec}"), Some(S(saved)), &[src])],
            1 => vec![Self::asm(&format!("s_or_saveexec_{exec}"), Some(S(saved)), &[src])],
            2 => vec![Self::asm(&format!("s_mov_{exec}"), Some(S(saved)), &[S(126)])],
            3 => vec![Self::asm(&format!("s_mov_{exec}"), Some(S(126)), &[src])],
            4 => vec![Self::asm(&format!("s_andn2_{exec}"), Some(S(126)), &[S(126), src])],
            5 => vec![assemble(self.rng.pick(&["v_cmpx_eq_u32", "v_cmpx_ne_u32", "v_cmpx_gt_u32"]), None, &[self.rng.pick(&[Code(128), Code(129), S(5)]), V(self.rng.pick(&[1, 3, 0]))], Mods::default()).unwrap_or_default()],
            6 => vec![Self::asm(&format!("s_{}_saveexec_b32", self.rng.pick(&["and", "or", "andn2"])), Some(S(self.rng.pick(&[12, 127, 125]))), &[src])],
            7 => vec![Self::asm(&format!("s_andn2_wrexec_{exec}"), Some(S(saved)), &[src])],
            8 => vec![Self::asm("s_mov_b32", Some(S(self.rng.pick(&[126, 127]))), &[src])],
            9 => vec![assemble(self.rng.pick(&["v_cmp_eq_u32", "v_cmp_ne_u32"]), Some(S(self.rng.pick(&[106, 126, 125, 20]))), &[self.rng.pick(&[Code(128), Code(129), S(5)]), V(self.rng.pick(&[1, 3, 0]))], Mods::default()).unwrap_or_default()],
            _ => {
                let target = self.rng.pick(&[self.pc, self.pc + 1, 92]);
                self.items.push(Item::Branch { op: self.rng.pick(&[0xBF88_0000, 0xBF89_0000]), to: self.items.len() + 3 });
                self.push(Self::asm("v_mov_b32", Some(V(25)), &[Code(242)]));
                self.push(Self::asm("v_readfirstlane_b32", Some(S(target)), &[V(25)]));
                return;
            }
        };
        for i in w.into_iter().filter(|i| !i.is_empty()) {
            self.push(i);
        }
    }

    fn counted_table_loop(&mut self) {
        use crate::harness::asm::Arg::{Code, Lit, S, V};
        let c = 102u8;
        let d = 1 + self.rng.below(3) as u32;
        let c0 = self.rng.below(3) as u32;
        let n = c0 + d * (1 + self.rng.below(4) as u32) + if self.rng.chance(10) { 1 } else { 0 };
        let p = self.pc;
        self.push(Self::asm("s_mov_b32", Some(S(c)), &[Code(128 + c0 as u16)]));
        let head = self.items.len();
        self.push(Self::asm("s_lshl_b32", Some(S(5)), &[S(c), Code(130)]));
        self.push(Self::asm("s_add_u32", Some(S(94)), &[S(p), S(5)]));
        self.push(Self::asm("s_addc_u32", Some(S(95)), &[S(p + 1), Code(128)]));
        if self.rng.chance(30)
            && let Some(i) = self.random_inst()
        {
            self.push(i);
        }
        let off = (4 * (self.rng.below(8) as i32 - 2)) as u32 & 0x1F_FFFF;
        self.push(vec![0xF400_0780 | 94 >> 1, 0xFA00_0000 | off]);
        self.push(Self::asm("v_mov_b32", Some(V(1)), &[S(30)]));
        let at = 4 * self.rng.below(16) as u32;
        self.push(Self::asm("v_mov_b32", Some(V(20)), &[Lit(at)]));
        self.push(Self::asm("ds_write_b32", None, &[V(20), V(1)]));
        self.push(Self::asm("s_add_u32", Some(S(c)), &[S(c), Code(128 + d as u16)]));
        self.push(Self::asm("s_cmp_eq_u32", None, &[S(c), Code(128 + n as u16)]));
        self.items.push(Item::Branch { op: 0xBF84_0000, to: head });
    }

    fn body(&mut self, n: usize, depth: u32) {
        use crate::harness::asm::Arg::{Code, S};
        let mut k = 0;
        while k < n {
            match self.rng.below(100) {
                0..=6 if k + 2 < n => {
                    let op = self.rng.pick(&[0xBF82_0000u32, 0xBF84_0000, 0xBF85_0000, 0xBF86_0000, 0xBF87_0000, 0xBF88_0000, 0xBF89_0000]);
                    let at = self.items.len();
                    self.items.push(Item::Branch { op, to: 0 });
                    let over = 1 + self.rng.below(3) as usize;
                    self.body(over, depth + 1);
                    let to = self.items.len();
                    self.items[at] = Item::Branch { op, to };
                    k += over + 1;
                }
                7..=9 if depth < 2 && k + 3 < n => {
                    let c = COUNTERS[depth as usize];
                    let turns = 129 + self.rng.below(3) as u16;
                    self.push(Self::asm("s_mov_b32", Some(S(c)), &[Code(turns)]));
                    let head = self.items.len();
                    let inner = 1 + self.rng.below(3) as usize;
                    self.body(inner, depth + 1);
                    self.push(Self::asm("s_sub_u32", Some(S(c)), &[S(c), Code(129)]));
                    self.push(Self::asm("s_cmp_lg_u32", None, &[S(c), Code(128)]));
                    self.items.push(Item::Branch { op: 0xBF85_0000, to: head });
                    k += inner + 4;
                }
                10..=12 => {
                    self.sink();
                    k += 1;
                }
                13 if depth == 0 && k + 4 < n => {
                    let f = self.rng.pick(&[40u8, 42, self.pc, 92]);
                    let getpc = self.items.len();
                    self.push(vec![0xBE80_1F00 | u32::from(f) << 16]);
                    let add = self.items.len();
                    self.items.push(Item::FarAdd { reg: f, getpc, to: 0, extra: 0 });
                    self.push(Self::asm("s_addc_u32", Some(S(f + 1)), &[S(f + 1), Code(128)]));
                    if self.rng.chance(30)
                        && let Some(i) = self.random_inst()
                    {
                        self.push(i);
                    }
                    self.push(vec![0xBE80_2000 | u32::from(f)]);
                    let over = 1 + self.rng.below(2) as usize;
                    self.body(over, depth + 1);
                    let to = self.items.len();
                    let extra = if self.rng.chance(15) { 4 * (self.rng.below(3) as i32 - 1) } else { 0 };
                    self.items[add] = Item::FarAdd { reg: f, getpc, to, extra };
                    k += over + 4;
                }
                14..=25 => {
                    self.pointer_op();
                    k += 1;
                }
                26..=31 => {
                    self.exec_op();
                    k += 1;
                }
                32 if depth == 0 => {
                    self.counted_table_loop();
                    k += 4;
                }
                33 | 34 => {
                    self.inline64_index_load();
                    k += 1;
                }
                35 | 36 => {
                    self.shared_vgpr_load();
                    k += 1;
                }
                37 | 38 if self.wave64 => {
                    self.carry_word_load();
                    k += 1;
                }
                39 | 40 => {
                    self.narrowed_carry_load();
                    k += 1;
                }
                41 | 42 => {
                    self.special_pair_load();
                    k += 1;
                }
                43 | 44 => {
                    self.flat_saddr_load();
                    k += 1;
                }
                _ => {
                    if let Some(i) = self.random_inst() {
                        self.push(i);
                        k += 1;
                    }
                }
            }
        }
    }

    fn program(mut self, seed: u64) -> Case {
        use crate::harness::asm::Arg::{Code, S, V};
        let pc = self.pc;
        self.push(vec![0xBE80_1F00 | u32::from(pc) << 16]);
        let point = self.rng.chance(60);
        let add = self.items.len();
        if point {
            self.items.push(Item::FarAdd { reg: pc, getpc: 0, to: usize::MAX, extra: 4 * self.rng.below(8) as i32 });
            self.push(Self::asm("s_addc_u32", Some(S(pc + 1)), &[S(pc + 1), Code(128)]));
        }
        if self.rng.chance(40) {
            self.push(Self::asm("v_mov_b32", Some(V(8)), &[S(pc)]));
            self.push(Self::asm("v_mov_b32", Some(V(9)), &[S(pc + 1)]));
        }
        let n = 4 + self.rng.below(30) as usize;
        self.body(n, 0);
        let call = self.rng.chance(12).then(|| {
            let dst = self.rng.pick(&[30u8, 40, 50, pc, 104, 105, 126, 125]);
            let at = self.items.len();
            self.items.push(Item::Call { dst, to: 0 });
            (at, dst)
        });
        for _ in 0..1 + self.rng.below(2) {
            if self.rng.chance(50) {
                self.code_load();
            } else {
                self.sink();
            }
        }
        if self.rng.chance(40) {
            self.indexed_code_load();
        }
        self.push(vec![S_ENDPGM]);
        if let Some((at, dst)) = call {
            let to = self.items.len();
            self.items[at] = Item::Call { dst, to };
            let inner = self.rng.below(4) as usize;
            self.body(inner, 2);
            self.push(vec![0xBE80_2000 | u32::from(dst)]);
        }
        let data_item = self.items.len();
        if point {
            self.items[add] = match self.items[add] {
                Item::FarAdd { reg, getpc, extra, .. } => Item::FarAdd { reg, getpc, to: data_item, extra },
                _ => unreachable!(),
            };
        }
        let len = |i: &Item| match i {
            Item::Inst(w) | Item::Less { words: w, .. } => w.len(),
            Item::Branch { .. } | Item::Call { .. } => 1,
            Item::FarAdd { .. } => 2,
        };
        let mut offsets = Vec::with_capacity(self.items.len() + 1);
        let mut at = 0usize;
        for i in &self.items {
            offsets.push(at);
            at += 4 * len(i);
        }
        offsets.push(at);
        let mut words: Vec<u32> = Vec::with_capacity(at / 4 + DATA);
        for (k, i) in self.items.iter().enumerate() {
            match *i {
                Item::Inst(ref w) => words.extend(w),
                Item::Branch { op, to } => {
                    let delta = (offsets[to] as i64 - offsets[k] as i64 - 4) / 4;
                    words.push(op | u32::from(delta as i16 as u16));
                }
                Item::Call { dst, to } => {
                    let delta = (offsets[to] as i64 - offsets[k] as i64 - 4) / 4;
                    words.push(0xBB00_0000 | u32::from(dst) << 16 | u32::from(delta as i16 as u16));
                }
                Item::FarAdd { reg, getpc, to, extra } => {
                    let to = if to == usize::MAX { data_item } else { to };
                    let lit = offsets[to] as i64 - offsets[getpc] as i64 - 4 + i64::from(extra);
                    words.push(0x8000_FF00 | u32::from(reg) << 16 | u32::from(reg));
                    words.push(lit as u32);
                }
                Item::Less { words: ref w, value, to } => {
                    let to = if to == usize::MAX { data_item } else { to };
                    words.extend(&w[..w.len() - 1]);
                    words.push(value.wrapping_sub(offsets[to] as u32));
                }
            }
        }
        for k in 0..DATA {
            words.push(0x1111_1111u32.wrapping_mul(k as u32 + 1));
        }
        let full = self.rng.chance(60);
        let lanes = if self.wave64 { u64::MAX } else { u64::from(u32::MAX) };
        let exec = if full { lanes } else { (self.rng.next() & lanes).max(1) };
        Case {
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            wave64: self.wave64,
            full,
            vgprs: self.vgprs,
            exec,
            seed,
            indexed: self.indexed.iter().map(|&i| offsets[i]).collect(),
        }
    }
}

pub(super) fn generate(seed: u64) -> Case {
    if seed % 10 == 9 {
        return float_guarded(seed);
    }
    let wave64 = Rng::new(seed ^ 0x5555).chance(40);
    Gen::new(seed, wave64).program(seed)
}

#[derive(Debug, PartialEq, Eq)]
struct Seen {
    writes: Vec<(u64, u8)>,
    side: Vec<u32>,
    exports: Vec<(u8, u64, u8, bool, bool, Vec<[u32; 4]>)>,
    messages: Vec<(u16, u32)>,
    code: Vec<(usize, u64)>,
}

type Loads = Vec<(usize, u64, Option<u64>)>;

fn run(case: &Case, program: &Program, base: u64) -> Result<(Seen, Loads, Vec<u8>), Trap> {
    let mut g = Gen::new(case.seed ^ 0xA5A5, case.wave64);
    let mut wave = g.wave();
    wave.s[usize::from(EXEC)] = case.exec as u32;
    wave.s[usize::from(EXEC) + 1] = if case.wave64 { (case.exec >> 32) as u32 } else { 0 };
    let mut host = Hashed;
    let mut m = Machine::new(program, wave, &mut host);
    m.code_base = base;
    m.limit = LIMIT;
    m.run()?;
    let lanes = if case.wave64 { 64 } else { 32 };
    let exports = m
        .fx
        .exports
        .iter()
        .map(|(t, s)| {
            let values = (0..lanes).filter(|l| s.lanes >> l & 1 == 1).map(|l| s.values[l]).collect();
            (*t, s.lanes, s.enabled, s.compr, s.done, values)
        })
        .collect();
    let seen = Seen {
        writes: m.fx.writes.iter().map(|(a, (b, _, _))| (*a, *b)).collect(),
        side: m.fx.side[..lanes].to_vec(),
        exports,
        messages: m.fx.messages,
        code: m.fx.loads.iter().filter_map(|&(at, _, c)| c.map(|c| (at, c))).collect(),
    };
    Ok((seen, m.fx.loads, m.wave.lds))
}

#[derive(Debug)]
pub(super) enum Outcome {
    Undecodable,
    Skipped(&'static str),
    Passed { refused: bool, differs: bool, ran: Ran },
    Violation(String),
}

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Ran {
    kept: u64,
    varied: u64,
    indexed: u64,
}

pub(super) fn check(seed: u64) -> Outcome {
    let case = generate(seed);
    check_case(&case)
}

pub(super) fn check_case(case: &Case) -> Outcome {
    let Ok(cfg) = Cfg::build(&case.code, case.wave64, 0) else {
        return Outcome::Undecodable;
    };
    let valu = [Encoding::Vop1, Encoding::Vop2, Encoding::Vopc, Encoding::Vop3, Encoding::Vop3p];
    let Ok(program) = Program::new(&case.code, case.wave64) else {
        return Outcome::Undecodable;
    };
    if program.insts.iter().any(|i| valu.contains(&i.encoding) && !opcodes()[&i.encoding].contains(&i.opcode)) {
        return Outcome::Skipped("a vector instruction the interpreter does not model");
    }
    let program = program.with_vgprs(case.vgprs);
    let runs = (run(case, &program, BASE_A), run(case, &program, BASE));
    let ((a, la, lds_a), (b, lb, lds_b)) = match runs {
        (Ok(a), Ok(b)) => (a, b),
        (Err(t), _) | (_, Err(t)) => {
            return Outcome::Skipped(match t {
                Trap::Limit { .. } => "step limit",
                Trap::Fault { .. } => "fault",
                Trap::Unsupported { .. } => "not interpreted",
                Trap::Jump { .. } => "jump outside the code",
            });
        }
    };
    let fixed = |x: &[(usize, u64, Option<u64>)], y: &[(usize, u64, Option<u64>)]| {
        let elsewhere: std::collections::HashSet<(usize, u64)> = y.iter().map(|&(at, addr, _)| (at, addr)).collect();
        x.iter().any(|&(at, addr, c)| c.is_some() && elsewhere.contains(&(at, addr)))
    };
    if fixed(&la, &lb) || fixed(&lb, &la) {
        return Outcome::Skipped("code read from a fixed address");
    }
    let shared_from = if case.wave64 { case.vgprs } else { 256 };
    let roots = [(Root::ProgramCounter, Some(case.code.len()))];
    let analysis = track(&cfg, &case.code, case.wave64, case.full, shared_from, &[], &roots);
    let differs = a != b || lds_a != lds_b;
    let report = |why: &str, analysis: &str| {
        format!(
            "seed {} ({why}): wave64={} full={} vgprs={} exec={:#x}\nanalysis: {analysis}\n{}\nbase {BASE_A:#x}: {a:x?}\nbase {BASE:#x}: {b:x?}",
            case.seed,
            case.wave64,
            case.full,
            case.vgprs,
            case.exec,
            listing(case)
        )
    };
    let sites: HashMap<usize, Site> = match analysis {
        Err(_) => return Outcome::Passed { refused: true, differs, ran: Ran::default() },
        Ok(s) => s,
    };
    let accepted = || format!("accepted, sites {:?}", sites.iter().map(|(at, s)| (*at, s.lowest)).collect::<BTreeMap<_, _>>());
    if differs {
        let why = match lds_a.iter().zip(&lds_b).position(|(a, b)| a != b) {
            Some(i) => format!("LDS at {i:#x}: {:#x} vs {:#x}", lds_a[i], lds_b[i]),
            None => "what is seen differs between the code bases".into(),
        };
        return Outcome::Violation(report(&why, &accepted()));
    }
    for (base, loads) in [(BASE_A, &la), (BASE, &lb)] {
        if let Some(&(at, addr, _)) = loads.iter().find(|&&(at, _, c)| c.is_none() && sites.contains_key(&at)) {
            return Outcome::Violation(report(
                &format!("accepted, and the load at {at:#x} kept as a load of the code reads {addr:#x} (base {base:#x}), outside the code"),
                &accepted(),
            ));
        }
    }
    for (base, loads) in [(BASE_A, &a.code), (BASE, &b.code)] {
        for &(at, offset) in loads {
            match sites.get(&at) {
                None => {
                    return Outcome::Violation(report(
                        &format!("accepted, and the load at {at:#x} reads the code at {offset:#x} (base {base:#x}), at no site the analysis keeps"),
                        &accepted(),
                    ));
                }
                Some(s) if (offset as usize) < s.lowest & !3 => {
                    return Outcome::Violation(report(
                        &format!("accepted, and the load at {at:#x} reads the code at {offset:#x} (base {base:#x}), below the floor {:#x}", s.lowest & !3),
                        &accepted(),
                    ));
                }
                _ => {}
            }
        }
    }
    let ran: std::collections::HashSet<usize> = la.iter().chain(&lb).map(|l| l.0).filter(|at| sites.contains_key(at)).collect();
    let mut read: HashMap<usize, std::collections::HashSet<u64>> = HashMap::new();
    for &(at, offset) in a.code.iter().chain(&b.code) {
        read.entry(at).or_default().insert(offset);
    }
    let ran = Ran {
        kept: ran.len() as u64,
        varied: read.values().filter(|o| o.len() > 1).count() as u64,
        indexed: ran.iter().filter(|at| case.indexed.contains(at)).count() as u64,
    };
    Outcome::Passed { refused: false, differs, ran }
}

fn listing(case: &Case) -> String {
    match decode(&case.code) {
        Ok(list) => list
            .iter()
            .map(|i| {
                let words: Vec<String> = i.words.iter().map(|w| format!("{w:08x}")).collect();
                format!("  {:#06x}  {:<28} {}", i.offset, words.join(" "), i.text(case.wave64))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Err(e) => format!("  (not decoded: {e})"),
    }
}

#[derive(Debug, Default)]
pub(super) struct Tally {
    pub seeds: u64,
    pub executed: u64,
    pub refused: u64,
    pub differs: u64,
    pub kept: u64,
    pub kept_programs: u64,
    pub varied: u64,
    pub indexed: u64,
    pub undecodable: u64,
    pub skipped: BTreeMap<&'static str, u64>,
    pub violations: Vec<String>,
}

impl Tally {
    fn add(&mut self, o: Outcome) {
        self.seeds += 1;
        match o {
            Outcome::Undecodable => self.undecodable += 1,
            Outcome::Skipped(why) => *self.skipped.entry(why).or_default() += 1,
            Outcome::Passed { refused, differs, ran } => {
                self.executed += 1;
                self.refused += u64::from(refused);
                self.differs += u64::from(differs);
                self.kept += ran.kept;
                self.kept_programs += u64::from(ran.kept > 0);
                self.varied += ran.varied;
                self.indexed += ran.indexed;
            }
            Outcome::Violation(v) => {
                self.executed += 1;
                self.violations.push(v);
            }
        }
    }

    fn merge(&mut self, o: Tally) {
        self.seeds += o.seeds;
        self.executed += o.executed;
        self.refused += o.refused;
        self.differs += o.differs;
        self.kept += o.kept;
        self.kept_programs += o.kept_programs;
        self.varied += o.varied;
        self.indexed += o.indexed;
        self.undecodable += o.undecodable;
        for (k, v) in o.skipped {
            *self.skipped.entry(k).or_default() += v;
        }
        self.violations.extend(o.violations);
    }

    fn summary(&self, secs: f64) -> String {
        format!(
            "{} seeds in {secs:.1} s ({:.0} programs/s): {} executed at both bases ({:.1}%), {} refused, {} differing between the bases; {} kept sites ran a load, in {} programs, {} of them at more than one offset, {} through a generated bounded index; {} undecodable; skipped {:?}; {} violations",
            self.seeds,
            self.seeds as f64 / secs.max(1e-9),
            self.executed,
            100.0 * self.executed as f64 / self.seeds.max(1) as f64,
            self.refused,
            self.differs,
            self.kept,
            self.kept_programs,
            self.varied,
            self.indexed,
            self.undecodable,
            self.skipped,
            self.violations.len()
        )
    }
}

const STUCK_SECS: u64 = 60;

pub(super) fn sweep(from: u64, n: u64, threads: usize, keep: usize) -> (Tally, f64) {
    opcodes();
    let start = Instant::now();
    let next = AtomicU64::new(from);
    let found = AtomicU64::new(0);
    let threads = threads.max(1);
    let busy: Vec<(AtomicU64, AtomicU64)> = (0..threads).map(|_| (AtomicU64::new(0), AtomicU64::new(u64::MAX))).collect();
    let (alive, all_done) = std::sync::mpsc::channel::<std::convert::Infallible>();
    let tallies: Vec<Tally> = std::thread::scope(|s| {
        let handles: Vec<_> = busy
            .iter()
            .map(|(seed_now, since)| {
                let (next, found, alive) = (&next, &found, alive.clone());
                s.spawn(move || {
                    let _alive = alive;
                    let mut t = Tally::default();
                    loop {
                        let seed = next.fetch_add(1, Ordering::Relaxed);
                        if seed >= from + n || found.load(Ordering::Relaxed) as usize >= keep {
                            break;
                        }
                        seed_now.store(seed, Ordering::Relaxed);
                        since.store(start.elapsed().as_millis() as u64, Ordering::Relaxed);
                        let o = check(seed);
                        since.store(u64::MAX, Ordering::Relaxed);
                        if matches!(o, Outcome::Violation(_)) {
                            found.fetch_add(1, Ordering::Relaxed);
                        }
                        t.add(o);
                    }
                    t
                })
            })
            .collect();
        drop(alive);
        // Disconnects once every worker has returned or panicked; the timeout is only the watchdog's tick.
        while all_done.recv_timeout(std::time::Duration::from_secs(1)) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            let now = start.elapsed().as_millis() as u64;
            for (seed_now, since) in &busy {
                let at = since.load(Ordering::Relaxed);
                if at != u64::MAX && now.saturating_sub(at) > 1000 * STUCK_SECS {
                    eprintln!("pcrel fuzz: seed {} has not finished in {STUCK_SECS} s", seed_now.load(Ordering::Relaxed));
                    std::process::exit(101);
                }
            }
        }
        handles.into_iter().map(|h| h.join().expect("a fuzz thread panicked")).collect()
    });
    let mut all = Tally::default();
    for t in tallies {
        all.merge(t);
    }
    (all, start.elapsed().as_secs_f64())
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

#[test]
fn generated_programs_whose_output_depends_on_the_pc_are_refused() {
    sweep_refuses_pc_dependence(1000);
}

fn sweep_refuses_pc_dependence(seeds: u64) {
    if let Some(seed) = env_u64("PCREL_FUZZ_SEED") {
        let case = generate(seed);
        eprintln!("{}", listing(&case));
        match check_case(&case) {
            Outcome::Violation(v) => panic!("{v}"),
            o => eprintln!("seed {seed}: {o:?}"),
        }
        return;
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    let (tally, secs) = sweep(0, seeds, threads, 3);
    eprintln!("pcrel fuzz: {}", tally.summary(secs));
    assert!(tally.violations.is_empty(), "{}", tally.violations.join("\n\n"));
    assert!(3 * tally.executed >= tally.seeds, "too few programs execute at both bases: {}", tally.summary(secs));
}

fn case_of(words: &[u32]) -> Case {
    let mut w = words.to_vec();
    w.push(S_ENDPGM);
    w.extend((0..DATA as u32).map(|k| 0x1111_1111u32.wrapping_mul(k + 1)));
    Case { code: w.iter().flat_map(|x| x.to_le_bytes()).collect(), wave64: false, full: true, vgprs: 256, exec: u64::from(u32::MAX), seed: 7, indexed: Vec::new() }
}

fn analysis_of(case: &Case) -> Result<BTreeMap<usize, usize>, String> {
    let cfg = Cfg::build(&case.code, case.wave64, 0).unwrap();
    let roots = [(Root::ProgramCounter, Some(case.code.len()))];
    match track(&cfg, &case.code, case.wave64, case.full, 256, &[], &roots) {
        Ok(s) => Ok(s.iter().map(|(at, s)| (*at, s.lowest)).collect()),
        Err(e) => Err(e.to_string()),
    }
}

fn seen_scalar(w: &mut Vec<u32>, s: u8) {
    use crate::harness::asm::Arg::S;
    w.extend(Gen::asm("v_mov_b32", Some(crate::harness::asm::Arg::V(1)), &[S(s)]));
    seen_vector(w, 1);
}

fn seen_vector(w: &mut Vec<u32>, v: u8) {
    use crate::harness::asm::Arg::{Lit, V};
    w.extend(Gen::asm("v_mov_b32", Some(V(20)), &[Lit(0)]));
    w.extend(Gen::asm("ds_write_b32", None, &[V(20), V(v)]));
}

fn refused_past_the_end(case: &Case) {
    let outcome = check_case(case);
    assert!(!matches!(outcome, Outcome::Violation(_)), "{outcome:?}");
    match analysis_of(case) {
        Err(why) => assert!(why.contains("may read past the end of the code") || why.contains("an offset it adds is not bounded"), "{why}"),
        Ok(sites) => panic!("accepted, sites {sites:?}\n{}", listing(case)),
    }
}

const GETPC_S0: u32 = 0xBE80_1F00; // s_getpc_b64 s[0:1]

#[test]
fn an_s_buffer_load_takes_its_immediate_offset_unsigned() {
    use crate::harness::asm::Arg::{Lit, S};
    for records in [None, Some(0xFFFF_FFFFu32)] {
        let mut w = vec![GETPC_S0];
        match records {
            Some(n) => w.extend(Gen::asm("s_mov_b32", Some(S(2)), &[Lit(n)])),
            None => w.extend(Gen::asm("s_or_b32", Some(S(2)), &[S(40), Lit(0xFFFF_FFFC)])),
        }
        w.extend(Gen::asm("s_mov_b32", Some(S(3)), &[Lit(0)]));
        w.extend([0xF420_0100, 0xFA1F_FFF8]); // s_buffer_load_dword s4, s[0:3], -8
        seen_scalar(&mut w, 4);
        refused_past_the_end(&case_of(&w));
    }
}

fn name_at(case: &Case, at: usize) -> String {
    let list = decode(&case.code).unwrap();
    list.iter().find(|i| i.offset == at).and_then(|i| i.name()).unwrap_or("?").to_string()
}

#[test]
fn an_s_load_adds_its_immediate_offset_signed() {
    use crate::harness::asm::Arg::{Code, Lit, S};
    let mut w = vec![GETPC_S0];
    w.extend(Gen::asm("s_add_u32", Some(S(0)), &[S(0), Lit(0)]));
    let lit = w.len() - 1;
    w.extend(Gen::asm("s_addc_u32", Some(S(1)), &[S(1), Code(128)]));
    let load = 4 * w.len();
    w.extend([0xF400_0100, 0xFA1F_FFF8]); // s_load_dword s4, s[0:1], -8
    seen_scalar(&mut w, 4);
    let data = 4 * (w.len() + 1);
    w[lit] = (data + 8 - 4) as u32;
    let case = case_of(&w);
    assert_eq!(analysis_of(&case), Ok(BTreeMap::from([(load, data)])));
    match check_case(&case) {
        Outcome::Passed { refused: false, ran, .. } => assert_eq!(ran.kept, 1),
        o => panic!("{o:?}"),
    }
}

#[test]
fn a_global_load_takes_its_vgpr_offset_unsigned_and_its_immediate_signed() {
    use crate::harness::asm::Arg::{Code, Lit, S, V};
    let mut w = vec![GETPC_S0];
    w.extend(Gen::asm("v_mov_b32", Some(V(2)), &[Lit(0xFFFF_FFF8)]));
    w.extend([0xDC30_8000, 0x0100_0002]); // global_load_dword v1, v2, s[0:1]
    seen_vector(&mut w, 1);
    refused_past_the_end(&case_of(&w));

    let mut w = vec![GETPC_S0];
    w.extend(Gen::asm("s_add_u32", Some(S(0)), &[S(0), Lit(0)]));
    let lit = w.len() - 1;
    w.extend(Gen::asm("s_addc_u32", Some(S(1)), &[S(1), Code(128)]));
    w.extend(Gen::asm("v_mov_b32", Some(V(2)), &[Code(128)]));
    let load = 4 * w.len();
    w.extend([0xDC30_8FF8, 0x0100_0002]); // global_load_dword v1, v2, s[0:1] offset:-8
    seen_vector(&mut w, 1);
    let data = 4 * (w.len() + 1);
    w[lit] = (data + 8 - 4) as u32;
    let case = case_of(&w);
    assert_eq!(name_at(&case, load), "global_load_dword");
    assert_eq!(analysis_of(&case), Ok(BTreeMap::from([(load, data)])));
    assert!(matches!(check_case(&case), Outcome::Passed { refused: false, .. }), "{:?}", check_case(&case));
}

fn descriptor(w: &mut Vec<u32>, records: u32, w3: u32) {
    use crate::harness::asm::Arg::{Lit, S};
    w.extend(Gen::asm("s_mov_b64", Some(S(24)), &[S(0)]));
    w.extend(Gen::asm("s_mov_b32", Some(S(26)), &[Lit(records)]));
    w.extend(Gen::asm("s_mov_b32", Some(S(27)), &[Lit(w3)]));
}

#[test]
fn a_buffer_load_adds_its_vgpr_offset() {
    use crate::harness::asm::Arg::{Lit, V};
    for mask in [0x3FC, 0xFFFF_FFFC] {
        let mut w = vec![GETPC_S0];
        descriptor(&mut w, 0xFFFF_FFFF, 3 << 28);
        w.extend(Gen::asm("v_and_b32", Some(V(2)), &[Lit(mask), V(5)]));
        w.extend([0xE030_1000, 0x8006_0102]); // buffer_load_dword v1, v2, s[24:27], 0 offen
        seen_vector(&mut w, 1);
        refused_past_the_end(&case_of(&w));
    }
}

#[test]
fn num_records_bounds_a_buffer_load_only_with_oob_select_3() {
    let program = |mode: u32| {
        let mut w = vec![GETPC_S0];
        descriptor(&mut w, 4, mode << 28);
        let load = w.len();
        w.extend([0xE030_0000, 0x8006_0100]); // buffer_load_dword v1, off, s[24:27], 0 offset:(past the end)
        seen_vector(&mut w, 1);
        let end = 4 * (w.len() + 1 + DATA);
        w[load] |= end as u32;
        (case_of(&w), 4 * load)
    };
    for mode in [1, 2] {
        refused_past_the_end(&program(mode).0);
    }
    let (case, load) = program(3);
    assert_eq!(analysis_of(&case), Ok(BTreeMap::from([(load, 4)])));
    assert!(matches!(check_case(&case), Outcome::Passed { refused: false, .. }), "{:?}", check_case(&case));
}

#[test]
fn an_oob_select_3_load_does_not_wrap_its_second_dword_into_range() {
    use crate::harness::asm::Arg::{Lit, S, V};
    for soff in [0xFFFF_FFFCu32, 0] {
        let mut w = vec![GETPC_S0];
        descriptor(&mut w, 8, 3 << 28);
        w.extend(Gen::asm("s_mov_b32", Some(S(28)), &[Lit(soff)]));
        let load = 4 * w.len();
        w.extend([0xE034_0000, 0x1C06_0100]); // buffer_load_dwordx2 v[1:2], off, s[24:27], s28
        seen_vector(&mut w, 1);
        w.extend(Gen::asm("v_mov_b32", Some(V(20)), &[Lit(4)]));
        w.extend(Gen::asm("ds_write_b32", None, &[V(20), V(2)]));
        let case = case_of(&w);
        assert_eq!(name_at(&case, load), "buffer_load_dwordx2");
        assert_eq!(
            analysis_of(&case),
            Ok(BTreeMap::from([(load, 4)])),
            "soffset {soff:#x}"
        );
        let outcome = check_case(&case);
        let same = matches!(
            outcome,
            Outcome::Passed {
                refused: false,
                differs: false,
                ..
            }
        );
        assert!(same, "soffset {soff:#x}: {outcome:?}");
    }
}

fn refused_soundly(case: &Case) {
    let outcome = check_case(case);
    assert!(!matches!(outcome, Outcome::Violation(_)), "{outcome:?}");
    let analysis = analysis_of(case);
    assert!(analysis.is_err(), "{analysis:?}\n{}", listing(case));
}

#[test]
fn a_64_bit_null_source_reads_exec_lo_in_its_high_word() {
    use crate::harness::asm::Arg::{Lit, S};
    let mut w = vec![0xBE81_047D, GETPC_S0]; // s_mov_b64 s[1:2], null; s_getpc_b64 s[0:1]
    w.extend(Gen::asm("s_mov_b32", Some(S(3)), &[Lit(0)]));
    w.extend([0xF420_0100, 0xFA00_1000]); // s_buffer_load_dword s4, s[0:3], null offset:0x1000
    seen_scalar(&mut w, 4);
    refused_soundly(&case_of(&w));
}

#[test]
fn a_64_bit_null_source_s_high_word_as_an_s_load_offset_is_exec_lo() {
    let mut w = vec![GETPC_S0, 0xBE84_047D]; // s_getpc_b64 s[0:1]; s_mov_b64 s[4:5], null
    w.extend([0xF400_0180, 0x0A00_0000]); // s_load_dword s6, s[0:1], s5
    seen_scalar(&mut w, 6);
    refused_soundly(&case_of(&w));
}

#[test]
fn a_null_source_s_low_word_reads_0() {
    for words in [vec![0xBE85_037D], vec![0xBE84_047D, 0xBE85_0304]] {
        let mut w = vec![GETPC_S0];
        w.extend(words);
        let load = 4 * w.len();
        w.extend([0xF400_0180, 0x0A00_0000]); // s_load_dword s6, s[0:1], s5
        seen_scalar(&mut w, 6);
        let case = case_of(&w);
        assert_eq!(name_at(&case, load), "s_load_dword");
        assert_eq!(analysis_of(&case), Ok(BTreeMap::from([(load, 4)])));
        let outcome = check_case(&case);
        let kept = matches!(outcome, Outcome::Passed { refused: false, .. });
        assert!(kept, "{outcome:?}");
    }
}

#[test]
fn a_global_load_of_several_dwords_reads_them_all() {
    use crate::harness::asm::Arg::{S, V};
    for (op, dwords, name) in [(13u32, 2u32, "global_load_dwordx2"), (14, 4, "global_load_dwordx4")] {
        for last in [1, dwords] {
            let mut w = vec![GETPC_S0];
            w.extend(Gen::asm("v_mov_b32", Some(V(8)), &[S(0)]));
            w.extend(Gen::asm("v_mov_b32", Some(V(9)), &[S(1)]));
            let load = w.len();
            w.extend([0xDC00_8000 | op << 18, 0x017D_0008]); // global_load_dwordxN v[1:], v[8:9], off offset:
            seen_vector(&mut w, dwords as u8);
            let end = 4 * (w.len() + 1 + DATA);
            w[load] |= (end - 4 * last as usize - 4) as u32;
            let case = case_of(&w);
            assert_eq!(name_at(&case, 4 * load), name);
            if last == 1 {
                refused_past_the_end(&case);
            } else {
                assert!(analysis_of(&case).is_ok_and(|s| s.contains_key(&(4 * load))), "{:?}", analysis_of(&case));
                assert!(matches!(check_case(&case), Outcome::Passed { refused: false, .. }), "{:?}", check_case(&case));
            }
        }
    }
}

#[test]
fn a_24_bit_product_takes_a_constant_s_low_24_bits() {
    use crate::harness::asm::Arg::{Code, Lit, S, V};
    for (k, kept) in [(0x1_0004u32, false), (0x100_0004, true)] {
        let mut w = vec![GETPC_S0];
        w.extend(Gen::asm("v_and_b32", Some(V(12)), &[Code(131), V(5)]));
        w.extend(Gen::asm("v_mul_u32_u24", Some(V(12)), &[Lit(k), V(12)]));
        w.extend(Gen::asm("v_mov_b32", Some(V(13)), &[Code(128)]));
        w.extend(Gen::vop3("v_add_co_u32", 8, 106, [0, 256 + 12, 128]));
        w.extend(Gen::asm("v_add_co_ci_u32", Some(V(9)), &[S(1), V(13)]));
        let load = 4 * w.len();
        w.extend([0xDC30_8000, 0x017D_0008]); // global_load_dword v1, v[8:9], off
        seen_vector(&mut w, 1);
        let case = case_of(&w);
        if kept {
            assert!(analysis_of(&case).is_ok_and(|s| s.contains_key(&load)), "{:?}", analysis_of(&case));
            assert!(matches!(check_case(&case), Outcome::Passed { refused: false, .. }), "{:?}", check_case(&case));
        } else {
            refused_past_the_end(&case);
        }
    }
}

#[test]
fn v_swap_b32_of_a_shared_vgpr_may_keep_its_word() {
    use crate::harness::asm::Arg::{Code, S, V};
    let mut wrong = Vec::new();
    for (d, s, pc) in [(32u8, 39u8, 32u8), (3, 32, 3), (32, 3, 3)] {
        let other = if pc == d { s } else { d };
        let mut w = vec![GETPC_S0];
        w.extend(Gen::vop3("v_mbcnt_lo_u32_b32", 4, 0, [193, 128, 128]));
        w.extend(Gen::vop3("v_mbcnt_hi_u32_b32", 4, 0, [193, 256 + 4, 128]));
        w.extend(Gen::asm("v_lshlrev_b32", Some(V(20)), &[Code(130), V(4)]));
        w.extend(Gen::asm("v_mov_b32", Some(V(pc)), &[S(0)]));
        w.extend(Gen::asm("v_mov_b32", Some(V(other)), &[Code(128)]));
        w.extend(Gen::asm("v_swap_b32", Some(V(d)), &[V(s)]));
        w.extend(Gen::asm("ds_write_b32", None, &[V(20), V(pc)]));
        let mut case = case_of(&w);
        case.wave64 = true;
        case.vgprs = 32;
        case.exec = u64::MAX;
        let outcome = check_case(&case);
        if !matches!(outcome, Outcome::Passed { refused: true, differs: true, .. }) {
            wrong.push(format!("v_swap_b32 v{d}, v{s}, the PC in v{pc}: {outcome:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

fn first_violation(ks: impl Iterator<Item = u32>, build: impl Fn(u32) -> Case) -> Option<String> {
    ks.map(build).find_map(|case| match check_case(&case) {
        Outcome::Violation(v) => Some(v),
        _ => None,
    })
}

#[test]
fn a_64_bit_salu_inline_float_source_is_the_f64_s_bits() {
    use crate::harness::asm::Arg::{Code, S};
    let mut wrong = Vec::new();
    for how in ["s_mov_b64", "s_cselect_b64", "s_cmov_b64"] {
        let build = |k: u32| {
            let mut w = vec![GETPC_S0];
            match how {
                "s_mov_b64" => w.extend(Gen::asm("s_mov_b64", Some(S(4)), &[Code(248)])),
                "s_cselect_b64" => {
                    w.extend(Gen::asm("s_cmp_eq_u32", None, &[Code(128), Code(128)]));
                    w.extend(Gen::asm("s_cselect_b64", Some(S(4)), &[Code(248), Code(128)]));
                }
                _ => {
                    w.extend(Gen::asm("s_mov_b64", Some(S(4)), &[Code(128)]));
                    w.extend(Gen::asm("s_cmp_eq_u32", None, &[Code(128), Code(128)]));
                    w.extend(Gen::asm("s_cmov_b64", Some(S(4)), &[Code(248)]));
                }
            }
            w.extend(Gen::asm("s_lshr_b32", Some(S(6)), &[S(4), Code(128 + 26)]));
            w.extend(Gen::asm("s_lshl_b32", Some(S(6)), &[S(6), Code(130)]));
            w.extend(Gen::asm("s_add_u32", Some(S(0)), &[S(0), S(6)]));
            w.extend(Gen::asm("s_addc_u32", Some(S(1)), &[S(1), Code(128)]));
            w.extend([0xF400_0380, 0xFA00_0000 | k]); // s_load_dword s14, s[0:1], k
            seen_scalar(&mut w, 14);
            case_of(&w)
        };
        if let Some(v) = first_violation((0..0x200).step_by(4), build) {
            wrong.push(format!("{how}: {v}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

fn wave64_of(mut case: Case) -> Case {
    case.wave64 = true;
    case.vgprs = 32;
    case.exec = u64::MAX;
    case
}

fn kept(case: &Case) -> bool {
    match check_case(case) {
        Outcome::Passed { refused: false, ran, .. } => ran.kept > 0,
        Outcome::Passed { refused: true, .. } => false,
        o => panic!("{o:?}\n{}", listing(case)),
    }
}

fn analysis_shared(case: &Case) -> Result<BTreeMap<usize, usize>, String> {
    let cfg = Cfg::build(&case.code, case.wave64, 0).unwrap();
    let roots = [(Root::ProgramCounter, Some(case.code.len()))];
    let shared_from = if case.wave64 { case.vgprs } else { 256 };
    match track(&cfg, &case.code, case.wave64, case.full, shared_from, &[], &roots) {
        Ok(s) => Ok(s.iter().map(|(at, s)| (*at, s.lowest)).collect()),
        Err(e) => Err(e.to_string()),
    }
}

#[test]
fn a_64_bit_shift_in_place_on_a_shared_vgpr_bounds_nothing() {
    shift_in_place_on_a_shared_vgpr_bounds_nothing(&[0, 4, 8, 12, 16, 20, 32, 48, 64, 0x80, 0x100, 0x200, 0x3fc]);
}

fn shift_in_place_on_a_shared_vgpr_bounds_nothing(offsets_tried: &[u32]) {
    use crate::harness::asm::Arg::{Code, V};
    let program = |r: u8, k: u32| {
        let mut w = vec![GETPC_S0];
        w.extend(Gen::asm("v_mov_b32", Some(V(r)), &[Code(131)]));
        w.extend(Gen::asm("v_mov_b32", Some(V(r + 1)), &[Code(128)]));
        w.extend(Gen::asm("v_lshlrev_b64", Some(V(r)), &[Code(130), V(r)]));
        w.extend([0xDC30_8000 | k, 0x0100_0000 | u32::from(r)]); // global_load_dword v1, v{r}, s[0:1] offset:k
        seen_vector(&mut w, 1);
        case_of(&w)
    };
    let offsets = || offsets_tried.iter().copied();
    let copied = |r: u8, k: u32| {
        let mut w = vec![GETPC_S0];
        w.extend(Gen::asm("v_mov_b32", Some(V(r)), &[Code(131)]));
        w.extend(Gen::asm("v_mov_b32", Some(V(r + 1)), &[Code(128)]));
        w.extend(Gen::asm("v_lshlrev_b64", Some(V(r)), &[Code(130), V(r)]));
        w.extend(Gen::asm("v_mov_b32", Some(V(12)), &[V(r)]));
        w.extend([0xDC30_8000 | k, 0x0100_000C]); // global_load_dword v1, v12, s[0:1] offset:k
        seen_vector(&mut w, 1);
        case_of(&w)
    };
    assert_eq!(first_violation(offsets(), |k| wave64_of(copied(40, k))), None);
    assert!(offsets().all(|k| !kept(&wave64_of(copied(40, k)))), "a load by a copy of the shared v40 kept");
    assert!(kept(&wave64_of(copied(10, 0))), "a load by a copy of the unshared v10 refused");
    assert_eq!(first_violation(offsets(), |k| wave64_of(program(40, k))), None);
    assert!(offsets().all(|k| !kept(&wave64_of(program(40, k)))), "a load by the shared v40 kept");
    assert_eq!(first_violation(offsets(), |k| wave64_of(program(10, k))), None);
    assert!(kept(&wave64_of(program(10, 0))), "the unshared v10's load refused");
    assert_eq!(first_violation(offsets(), |k| program(40, k)), None);
    assert!(kept(&program(40, 0)), "a wave32's v40 load refused");
}

#[test]
fn a_load_into_its_own_shared_address_register_is_refused() {
    use crate::harness::asm::Arg::{Lit, S, V};
    let global = |r: u8| {
        let mut w = vec![GETPC_S0];
        w.extend(Gen::asm("v_mov_b32", Some(V(r)), &[S(0)]));
        w.extend(Gen::asm("v_mov_b32", Some(V(r + 1)), &[S(1)]));
        let r = u32::from(r);
        w.extend([0xDC30_8000, r << 24 | 0x007D_0000 | r]);
        seen_vector(&mut w, r as u8);
        case_of(&w)
    };
    let buffer = |r: u8| {
        let mut w = vec![GETPC_S0];
        descriptor(&mut w, 0xFFFF_FFFF, 3 << 28);
        w.extend(Gen::asm("v_and_b32", Some(V(r)), &[Lit(0x3C), V(5)]));
        let r = u32::from(r);
        w.extend([0xE030_1000, 0x8006_0000 | r << 8 | r]);
        seen_vector(&mut w, r as u8);
        case_of(&w)
    };
    for (name, program) in [("global", &global as &dyn Fn(u8) -> Case), ("buffer", &buffer)] {
        let shared = wave64_of(program(40));
        assert!(!kept(&shared), "{name}: the load into the shared v40 kept\n{}", listing(&shared));
        assert!(kept(&wave64_of(program(10))), "{name}: the load into the unshared v10 refused");
        assert!(kept(&program(40)), "{name}: a wave32's load into v40 refused");
    }
}

#[test]
fn a_load_of_the_code_by_a_shared_vgpr_is_refused() {
    let global = |r: u32| [GETPC_S0, 0xDC30_8000, 0x0100_0000 | r]; // global_load_dword v1, v{r}, s[0:1]
    let buffer = |r: u32| {
        let mut w = vec![GETPC_S0];
        descriptor(&mut w, 0xFFFF_FFFF, 3 << 28);
        w.extend([0xE030_1000, 0x8006_0100 | r]); // buffer_load_dword v1, v{r}, s[24:27], 0 offen
        w
    };
    super::CEILINGS.with(|c| c.set(false));
    let verdicts: Vec<(u32, Result<BTreeMap<usize, usize>, String>)> = [global(40).to_vec(), buffer(40), global(10).to_vec(), buffer(10)]
        .into_iter()
        .zip([40, 40, 10, 10])
        .map(|(mut w, r)| {
            seen_vector(&mut w, 1);
            (r, analysis_shared(&wave64_of(case_of(&w))))
        })
        .collect();
    super::CEILINGS.with(|c| c.set(true));
    for (r, verdict) in verdicts {
        match (r, verdict) {
            (40, Err(why)) => assert!(why.contains("shared VGPR"), "{why}"),
            (10, Ok(sites)) => assert_eq!(sites.len(), 1, "{sites:?}"),
            (r, v) => panic!("v{r}: {v:?}"),
        }
    }
}

#[test]
fn a_global_load_with_saddr_exec_hi_is_refused() {
    use crate::harness::asm::Arg::{S, V};
    let of = |w0: u32| {
        let mut w = vec![GETPC_S0];
        w.extend(Gen::asm("v_mov_b32", Some(V(8)), &[S(0)]));
        w.extend(Gen::asm("v_mov_b32", Some(V(9)), &[S(1)]));
        w.extend([w0, 0x017F_0008]); // v1, v8 or v[8:9], SADDR field 0x7F
        seen_vector(&mut w, 1);
        case_of(&w)
    };
    let global = of(0xDC30_8000);
    assert_eq!(name_at(&global, 12), "global_load_dword");
    let why = analysis_of(&global).unwrap_err();
    assert!(why.contains("address with SADDR 0x7F built from"), "{why}");
    refused_soundly(&global);
    refused_soundly(&wave64_of(global));

    let flat = of(0xDC30_0000);
    assert_eq!(name_at(&flat, 12), "flat_load_dword");
    assert_eq!(analysis_of(&flat), Ok(BTreeMap::from([(12, 4)])));
    assert!(kept(&flat) && kept(&wave64_of(flat)));
}

/// A code load at the pc plus 4 * j, j = cvt_i32(0.5 * x + c), with x's range set only by float
/// compares on k * x that narrow EXEC, at times on the else side of them.
fn float_guarded(seed: u64) -> Case {
    use crate::harness::asm::Arg::{Code, Lit, S, V};
    use crate::harness::asm::{Mods, assemble};
    let mut rng = Rng::new(seed);
    let f = |x: f32| Lit(x.to_bits());
    let compare = |name: &str, dst: Option<crate::harness::asm::Arg>, c: f32| {
        assemble(name, dst, &[f(c), V(14)], Mods::default()).unwrap()
    };
    let k = rng.pick(&[0.5f32, 2.0, -0.5]);
    let (lo, hi, top) = (rng.pick(&[-3.0f32, -1.0, 0.0]), rng.pick(&[3.0f32, 5.0]), rng.pick(&[6.0f32, 9.0]));
    let written = rng.below(8);
    let write = |w: &mut Vec<u32>, v: u8| w.extend(Gen::asm("v_mov_b32", Some(V(v)), &[V(1)]));
    let mut w = vec![GETPC_S0];
    for i in [
        Gen::asm("s_mov_b32", Some(S(20)), &[S(126)]),
        Gen::asm("v_and_b32", Some(V(13)), &[Code(128 + 31), V(13)]),
        Gen::asm("v_cvt_f32_u32", Some(V(13)), &[V(13)]),
        Gen::asm("v_fma_f32", Some(V(13)), &[V(13), Code(240), f(-8.0)]),
        Gen::asm(rng.pick(&["v_mul_f32", "v_mul_legacy_f32"]), Some(V(14)), &[f(k), V(13)]),
    ] {
        w.extend(i);
    }
    if written == 0 {
        write(&mut w, 13);
    }
    w.extend(compare(rng.pick(&["v_cmpx_lt_f32", "v_cmpx_le_f32"]), None, lo * k.abs()));
    w.extend(compare("v_cmp_gt_f32", Some(S(106)), hi * k.abs()));
    if written == 1 {
        write(&mut w, 14);
    }
    w.extend(Gen::asm("s_and_saveexec_b32", Some(S(22)), &[S(106)]));
    if rng.chance(50) {
        w.extend(Gen::asm("v_mov_b32", Some(V(13)), &[V(0)]));
        w.extend(Gen::asm("s_andn2_b32", Some(S(126)), &[S(rng.pick(&[22, 22, 20])), S(rng.pick(&[126, 126, 106]))]));
        w.extend(compare("v_cmpx_gt_f32", None, top * k.abs()));
    }
    for i in [
        Gen::asm("v_fma_f32", Some(V(12)), &[V(13), Code(240), f(rng.pick(&[0.0f32, 1.0, 2.0]))]),
        Gen::asm("v_cvt_i32_f32", Some(V(12)), &[V(12)]),
        Gen::asm("v_ashrrev_i32", Some(V(13)), &[Code(128 + 31), V(12)]),
        Gen::asm("v_lshlrev_b64", Some(V(16)), &[Code(130), V(12)]),
        vec![0xD70F_6A10, 0x0000_0110], // v_add_co_u32 v16, vcc_lo, v16, s0
        Gen::asm("v_add_co_ci_u32", Some(V(17)), &[S(1), V(17)]),
        vec![0xDC30_8000, 0x017D_0010], // global_load_dword v1, v[16:17], off
    ] {
        w.extend(i);
    }
    seen_vector(&mut w, 1);
    Case { seed, ..case_of(&w) }
}

