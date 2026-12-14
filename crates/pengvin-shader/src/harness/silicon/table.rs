
use super::{Case, HALVES_TOWARD_ZERO, NEAREST, eligible};
use crate::gfx10::exec::Program;
use crate::gfx10::{Encoding, Fields, Instruction, form};

pub const TOWARD_ZERO: u8 = NEAREST | 0x0F;

const V: u32 = 256;
/// VALU sources: v4, v6, v8, two apart so a 64-bit source has its pair; the result goes to v12
/// (up to four dwords) and a lane mask to s[10:11].
const VSRC: [u32; 3] = [V + 4, V + 6, V + 8];
const VDST: u32 = 12;
const MASK_DST: u32 = 10;
/// SALU sources s[12:13] and s[14:15], result s[10:11].
const SSRC: [u32; 2] = [12, 14];
const SDST: u32 = 10;

const IMM16: &[u16] = &[0x0000, 0x0001, 0x0020, 0x7FFF, 0x8000, 0xFF80, 0xFFFF];
/// The MODE fields `s_getreg_b32` and `s_setreg_b32` are run with: all of it, and the halves'
/// rounding (offset 2, size 2).
const MODE_FIELDS: &[u16] = &[1 | 31 << 11, 1 | 2 << 6 | 1 << 11];

const VOP3B: &[&str] = &[
    "v_add_co_u32",
    "v_sub_co_u32",
    "v_subrev_co_u32",
    "v_add_co_ci_u32",
    "v_sub_co_ci_u32",
    "v_subrev_co_ci_u32",
    "v_div_scale_f32",
    "v_div_scale_f64",
    "v_mad_u64_u32",
    "v_mad_i64_i32",
];

fn opcodes() -> Vec<(Encoding, u16, &'static str)> {
    let ranges: [(Encoding, Vec<u16>); 9] = [
        (Encoding::Sop2, (0..0x80).collect()),
        (Encoding::Sopk, (0..0x20).collect()),
        (Encoding::Sop1, (0..0x100).collect()),
        (Encoding::Sopc, (0..0x80).collect()),
        (Encoding::Vop1, (0..0x100).collect()),
        (Encoding::Vop2, (0..0x40).collect()),
        (Encoding::Vopc, (0..0x100).collect()),
        (Encoding::Vop3, (0x140..0x180).chain(0x200..0x400).collect()),
        (Encoding::Vop3p, (0..0x80).collect()),
    ];
    let mut out = Vec::new();
    for (encoding, ops) in ranges {
        for op in ops {
            if let Some(name) = Instruction::new(0, encoding, op, Vec::new()).name() {
                out.push((encoding, op, name));
            }
        }
    }
    out
}

fn types(name: &str) -> impl Iterator<Item = &str> {
    name.split('_').filter(|t| {
        t.len() >= 2
            && matches!(t.as_bytes()[0], b'f' | b'i' | b'u' | b'b')
            && t[1..].bytes().all(|b| b.is_ascii_digit())
    })
}

fn float_source(name: &str) -> bool {
    !name.contains("ubyte") && types(name).last().is_some_and(|t| t.starts_with('f'))
}

fn float_result(name: &str) -> bool {
    types(name).next().is_some_and(|t| t.starts_with('f'))
}

fn floats(name: &str) -> bool {
    types(name).any(|t| t.starts_with('f')) || name.contains("ubyte") || name.contains("mix")
}

fn literal(name: &str) -> Option<u32> {
    let k = ["mk_f32", "ak_f32", "mk_f16", "ak_f16"]
        .iter()
        .any(|s| name.ends_with(s));
    k.then(|| {
        if name.ends_with("f16") {
            0x4248
        } else {
            0x4049_0FDB
        }
    })
}

fn vop3(op: u32, dst: u32, sdst: u32, src: [u32; 3], neg: u32, omod: u32, clamp: bool) -> Vec<u32> {
    vec![
        0x35 << 26 | op << 16 | u32::from(clamp) << 15 | (sdst & 0x7F) << 8 | dst,
        neg << 29 | omod << 27 | src[2] << 18 | src[1] << 9 | src[0],
    ]
}

fn vop3_sources(name: &str) -> [u32; 3] {
    match name {
        "v_readlane_b32" => [VSRC[0], 14, 0],
        "v_writelane_b32" => [14, 16, 0],
        "v_permlane16_b32" | "v_permlanex16_b32" => [VSRC[0], 14, 16],
        _ => VSRC,
    }
}

fn vop3_dst(name: &str) -> u32 {
    if name == "v_readlane_b32" { SDST } else { VDST }
}

fn plain(encoding: Encoding, op: u16, name: &'static str) -> Vec<Vec<u32>> {
    let op = u32::from(op);
    let [s0, s1] = SSRC;
    let [v0, v1, v2] = VSRC;
    match encoding {
        Encoding::Sop2 => vec![vec![2 << 30 | op << 23 | SDST << 16 | s1 << 8 | s0]],
        Encoding::Sop1 => vec![vec![0x17D << 23 | SDST << 16 | op << 8 | s0]],
        Encoding::Sopc => vec![vec![0x17E << 23 | op << 16 | s1 << 8 | s0]],
        Encoding::Sopk => if name.starts_with("s_getreg") || name.starts_with("s_setreg") {
            MODE_FIELDS
        } else {
            IMM16
        }
        .iter()
        .map(|&imm| vec![0xB << 28 | op << 23 | SDST << 16 | u32::from(imm)])
        .collect(),
        Encoding::Vop1 => vec![vec![0x3F << 25 | VDST << 17 | op << 9 | v0]],
        Encoding::Vop2 => vec![
            [op << 25 | VDST << 17 | (v1 - V) << 9 | v0]
                .into_iter()
                .chain(literal(name))
                .collect(),
        ],
        Encoding::Vopc => vec![vec![0x3E << 25 | op << 17 | (v1 - V) << 9 | v0]],
        Encoding::Vop3 => {
            let sdst = if VOP3B.contains(&name) { MASK_DST } else { 0 };
            vec![vop3(
                op,
                vop3_dst(name),
                sdst,
                vop3_sources(name),
                0,
                0,
                false,
            )]
        }
        Encoding::Vop3p => {
            let hi = if name.contains("mix") { 0 } else { 1 };
            vec![vec![
                0xCC00_0000 | op << 16 | hi << 14 | VDST,
                (hi * 3) << 27 | v2 << 18 | v1 << 9 | v0,
            ]]
        }
        _ => Vec::new(),
    }
}

fn modifiers(encoding: Encoding, op: u16, name: &'static str) -> Vec<Vec<u32>> {
    if !float_source(name)
        || literal(name).is_some()
        || name.contains("_dot")
        || name.starts_with("v_pk_")
    {
        return Vec::new();
    }
    let op = u32::from(op);
    let (op, src, dst) = match encoding {
        Encoding::Vopc => (op, [VSRC[0], VSRC[1], 0], MASK_DST),
        Encoding::Vop2 => (0x100 + op, [VSRC[0], VSRC[1], 0], VDST),
        Encoding::Vop1 => (0x180 + op, [VSRC[0], 0, 0], VDST),
        Encoding::Vop3 => (op, vop3_sources(name), VDST),
        _ => return Vec::new(),
    };
    let carry = VOP3B.contains(&name);
    let sdst = if carry { MASK_DST } else { 0 };
    let Some(count) = decoded(&vop3(op, dst, sdst, src, 0, 0, false)).and_then(|(_, f)| match f {
        Fields::Valu(v) => Some(v.src.len()),
        _ => None,
    }) else {
        return Vec::new();
    };
    let all = if name.contains("_class_") {
        1
    } else {
        (1u32 << count.min(3)) - 1
    };
    let mut out = vec![vop3(op, dst, sdst, src, all, 0, false)];
    if !carry {
        out.push(vop3(op, dst, all, src, 0, 0, false));
    }
    if encoding != Encoding::Vopc && float_result(name) {
        out.push(vop3(op, dst, sdst, src, 0, 0, true));
        out.push(vop3(op, dst, sdst, src, 0, 1, false));
        out.push(vop3(op, dst, sdst, src, 0, 3, false));
    }
    out
}

fn decoded(words: &[u32]) -> Option<(Instruction, Fields)> {
    let code: Vec<u8> = words
        .iter()
        .chain([&crate::harness::asm::END])
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let program = Program::new(&code, true).ok()?;
    let [inst, end] = &program.insts[..] else {
        return None;
    };
    (inst.words == words && end.name() == Some("s_endpgm"))
        .then(|| (inst.clone(), program.fields[0].clone()))
}

pub fn table_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for (encoding, op, name) in opcodes() {
        let words = plain(encoding, op, name)
            .into_iter()
            .chain(modifiers(encoding, op, name));
        for words in words {
            let Some((inst, fields)) = decoded(&words) else {
                continue;
            };
            if inst.name() != Some(name)
                || name.contains("movrel")
                || eligible(&inst, &fields).is_err()
            {
                continue;
            }
            let scalar = matches!(
                encoding,
                Encoding::Sop1 | Encoding::Sop2 | Encoding::Sopc | Encoding::Sopk
            );
            let modes: &[u8] = if !scalar && floats(name) {
                &[NEAREST, HALVES_TOWARD_ZERO, TOWARD_ZERO]
            } else {
                &[NEAREST]
            };
            for &mode in modes {
                cases.push(Case {
                    form: form(&inst, &fields),
                    wave64: true,
                    mode,
                    words: words.clone(),
                    note: String::new(),
                });
            }
        }
    }
    cases.sort_by(|a, b| {
        a.form
            .cmp(&b.form)
            .then(a.mode.cmp(&b.mode))
            .then(a.words.cmp(&b.words))
    });
    cases.dedup();
    cases
}
