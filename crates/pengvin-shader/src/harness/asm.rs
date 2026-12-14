use crate::gfx10::{Encoding, Instruction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arg {
    S(u8),
    V(u8),
    Code(u16),
    Lit(u32),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub neg: u8,
    pub abs: u8,
    pub clamp: bool,
    pub omod: u8,
    pub opsel: u8,
    pub opsel_hi: u8,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sdwa {
    pub dst_sel: u8,
    pub dst_unused: u8,
    pub clamp: bool,
    pub omod: u8,
    pub sel: [u8; 2],
    pub sext: [bool; 2],
    pub neg: [bool; 2],
    pub abs: [bool; 2],
}

pub const DWORD: u8 = 6;

pub const END: u32 = 0xBF81_0000;

fn find(encoding: Encoding, name: &str) -> Option<u32> {
    let named = |op: &u16| Instruction::new(0, encoding, *op, Vec::new()).name() == Some(name);
    match encoding {
        Encoding::Vop3 => (0x140..0x180).chain(0x200..0x400).find(named),
        Encoding::Sopk => (0..0x20).find(named),
        Encoding::Vop2 => (0..0x40).find(named),
        _ => (0..0x100).find(named),
    }
    .map(u32::from)
}

fn source(arg: Arg, vector: bool, literal: &mut Option<u32>) -> Option<u32> {
    match arg {
        Arg::S(n) if n < 128 => Some(u32::from(n)),
        Arg::V(n) if vector => Some(256 + u32::from(n)),
        Arg::Code(code) if code < 256 => Some(u32::from(code)),
        Arg::Lit(value) if literal.is_none() => {
            *literal = Some(value);
            Some(255)
        }
        _ => None,
    }
}

fn register(arg: Option<Arg>) -> Option<u32> {
    match arg? {
        Arg::S(n) if n < 128 => Some(u32::from(n)),
        Arg::V(n) => Some(u32::from(n)),
        _ => None,
    }
}

pub fn assemble(name: &str, dst: Option<Arg>, src: &[Arg], mods: Mods) -> Option<Vec<u32>> {
    let mut literal = None;
    let mut words = Vec::with_capacity(3);
    let plain = mods == Mods::default();
    if let Some(op) = find(Encoding::Sop2, name) {
        let [a, b] = *src else { return None };
        let (a, b) = (source(a, false, &mut literal)?, source(b, false, &mut literal)?);
        words.push(2 << 30 | op << 23 | register(dst)? << 16 | b << 8 | a);
    } else if let Some(op) = find(Encoding::Sopc, name) {
        let [a, b] = *src else { return None };
        let (a, b) = (source(a, false, &mut literal)?, source(b, false, &mut literal)?);
        words.push(0x17E << 23 | op << 16 | b << 8 | a);
    } else if let Some(op) = find(Encoding::Sop1, name) {
        let [a] = *src else { return None };
        let a = source(a, false, &mut literal)?;
        words.push(0x17D << 23 | register(dst)? << 16 | op << 8 | a);
    } else if let Some(op) = find(Encoding::Sopk, name) {
        let [Arg::Code(imm)] = *src else { return None };
        words.push(0xB << 28 | op << 23 | register(dst)? << 16 | u32::from(imm));
    } else if let Some(op) = find(Encoding::Ds, name) {
        let Some(Arg::V(addr)) = src.first().copied() else { return None };
        let data0 = match src.get(1).copied() {
            Some(Arg::V(n)) => u32::from(n),
            None => 0,
            _ => return None,
        };
        let data1 = match src.get(2).copied() {
            Some(Arg::V(n)) => u32::from(n),
            None => 0,
            _ => return None,
        };
        let vdst = match dst {
            Some(Arg::V(n)) => u32::from(n),
            None => 0,
            _ => return None,
        };
        words.push(0x36 << 26 | op << 18);
        words.push(vdst << 24 | data1 << 16 | data0 << 8 | u32::from(addr));
    } else if let Some(op) = find(Encoding::Vop3p, name) {
        let mut codes = [0u32; 3];
        for (code, arg) in codes.iter_mut().zip(src) {
            *code = source(*arg, true, &mut literal)?;
        }
        if src.is_empty() || src.len() > 3 {
            return None;
        }
        let hi = u32::from(mods.opsel_hi);
        words.push(0x33 << 26 | op << 16 | u32::from(mods.clamp) << 15 | (hi >> 2 & 1) << 14 | u32::from(mods.opsel & 7) << 11 | u32::from(mods.abs & 7) << 8 | register(dst)?);
        words.push(u32::from(mods.neg & 7) << 29 | (hi & 3) << 27 | codes[2] << 18 | codes[1] << 9 | codes[0]);
    } else {
        let (vop3, short): (u32, Option<u32>) = if let Some(op) = find(Encoding::Vopc, name) {
            let fits = plain && dst.is_none() && matches!(src, [_, Arg::V(_)]);
            (op, fits.then_some(0x3E << 25 | op << 17))
        } else if let Some(op) = find(Encoding::Vop2, name) {
            let fits = plain && matches!(dst, Some(Arg::V(_))) && matches!(src, [_, Arg::V(_)]);
            (0x100 + op, fits.then_some(op << 25))
        } else if let Some(op) = find(Encoding::Vop1, name) {
            let fits = plain && src.len() == 1;
            (0x180 + op, fits.then_some(0x3F << 25 | op << 9))
        } else {
            (find(Encoding::Vop3, name)?, None)
        };
        match (short, src) {
            (Some(head), [a]) => {
                let a = source(*a, true, &mut literal)?;
                words.push(head | register(dst)? << 17 | a);
            }
            (Some(head), [a, Arg::V(b)]) => {
                let a = source(*a, true, &mut literal)?;
                let d = if dst.is_some() { register(dst)? << 17 } else { 0 };
                words.push(head | d | u32::from(*b) << 9 | a);
            }
            _ => {
                let d = match dst {
                    Some(_) => register(dst)?,
                    None => 106,
                };
                let mut codes = [0u32; 3];
                for (code, arg) in codes.iter_mut().zip(src) {
                    *code = source(*arg, true, &mut literal)?;
                }
                if src.is_empty() || src.len() > 3 {
                    return None;
                }
                words.push(0x35 << 26 | vop3 << 16 | u32::from(mods.clamp) << 15 | u32::from(mods.opsel & 15) << 11 | u32::from(mods.abs & 7) << 8 | d);
                words.push(u32::from(mods.neg & 7) << 29 | u32::from(mods.omod & 3) << 27 | codes[2] << 18 | codes[1] << 9 | codes[0]);
            }
        }
    }
    words.extend(literal);
    Some(words)
}

pub fn assemble_sdwa(name: &str, dst: Option<Arg>, src: &[Arg], sdwa: Sdwa) -> Option<Vec<u32>> {
    let source = |k: usize| u32::from(sdwa.sel[k] & 7) | u32::from(sdwa.sext[k]) << 3 | u32::from(sdwa.neg[k]) << 4 | u32::from(sdwa.abs[k]) << 5;
    let first = |arg: Arg| match arg {
        Arg::V(n) => Some(u32::from(n)),
        Arg::S(n) if n < 128 => Some(u32::from(n) | 1 << 23),
        Arg::Code(code) if (128..256).contains(&code) => Some(u32::from(code) | 1 << 23),
        _ => None,
    };
    let output = u32::from(sdwa.dst_sel & 7) << 8 | u32::from(sdwa.dst_unused & 3) << 11 | u32::from(sdwa.clamp) << 13 | u32::from(sdwa.omod & 3) << 14;
    if let Some(op) = find(Encoding::Vopc, name) {
        let (None, [a, Arg::V(b)]) = (dst, src) else { return None };
        return Some(vec![0x3E << 25 | op << 17 | u32::from(*b) << 9 | 0xF9, first(*a)? | source(0) << 16 | source(1) << 24]);
    }
    let Some(Arg::V(d)) = dst else { return None };
    if let Some(op) = find(Encoding::Vop2, name) {
        let [a, Arg::V(b)] = *src else { return None };
        return Some(vec![op << 25 | u32::from(d) << 17 | u32::from(b) << 9 | 0xF9, first(a)? | output | source(0) << 16 | source(1) << 24]);
    }
    let op = find(Encoding::Vop1, name)?;
    let [a] = *src else { return None };
    Some(vec![0x3F << 25 | u32::from(d) << 17 | op << 9 | 0xF9, first(a)? | output | source(0) << 16])
}

pub fn program(instructions: &[Vec<u32>]) -> Vec<u8> {
    instructions.iter().flatten().chain([&END]).flat_map(|w| w.to_le_bytes()).collect()
}
