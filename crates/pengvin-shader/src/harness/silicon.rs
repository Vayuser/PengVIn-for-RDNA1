use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

pub mod program;
mod table;

pub use table::{TOWARD_ZERO, table_cases};

use super::asm::{Arg, END, Mods, assemble};
use crate::gfx10::exec::{
    APPROX, EXEC, FLOAT_MODE, Host, M0, Machine, NAN, OPAQUE, Program, VCC, Wave,
};
use crate::gfx10::{Dpp, Encoding, Fields, Instruction, Operand, decode, form};

pub const NEAREST: u8 = FLOAT_MODE;
pub const HALVES_TOWARD_ZERO: u8 = FLOAT_MODE | 0x0C;

pub const SLOT_VCC: usize = 0;
pub const SLOT_M0: usize = 2;
pub const SLOT_EXEC: usize = 3;
pub const SLOT_SCC: usize = 5;
pub const SLOT_MODE: usize = 6;
pub const SPECIAL: usize = 8;

const BLOCK_ADDRESS: u64 = 0x7_0000_0000;
const MODE_HWREG: u16 = 1 | 31 << 11;

pub const MISSING_ON_GFX103: &[&str] = &[
    "v_mac_f32",
    "v_mad_f32",
    "v_madak_f32",
    "v_madmk_f32",
    "v_mac_legacy_f32",
    "v_mad_legacy_f32",
    // VOP3 0x16b is gfx1010's: LLVM rejects it for gfx1030, and a gfx10.3 card writes no product.
    "v_mul_lo_i32",
];

/// Whether the card behind a fixture's `info` lacks the case's opcode: what it wrote for one is
/// no answer, so a run leaves such a case out and a check of a fixture that has one does too.
pub fn lacks(info: &str, case: &Case) -> bool {
    info.lines()
        .any(|l| l.strip_prefix("gfx=").is_some_and(|g| g.starts_with("10.3")))
        && MISSING_ON_GFX103.contains(&case.name())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Case {
    pub form: String,
    pub wave64: bool,
    pub mode: u8,
    pub words: Vec<u32>,
    pub note: String,
}

impl Case {
    pub fn line(&self) -> String {
        let words: Vec<String> = self.words.iter().map(|w| format!("{w:08x}")).collect();
        let line = format!(
            "{}\t{}\t{:02x}\t{}",
            self.form,
            if self.wave64 { 64 } else { 32 },
            self.mode,
            words.join(" ")
        );
        if self.note.is_empty() {
            line
        } else {
            format!("{line}\t{}", self.note)
        }
    }

    pub fn parse(line: &str) -> Option<Case> {
        let mut f = line.split('\t');
        let form = f.next()?.to_owned();
        let wave64 = match f.next()? {
            "64" => true,
            "32" => false,
            _ => return None,
        };
        let mode = u8::from_str_radix(f.next()?, 16).ok()?;
        let words = f
            .next()?
            .split(' ')
            .map(|w| u32::from_str_radix(w, 16).ok())
            .collect::<Option<Vec<_>>>()?;
        let note = f.next().unwrap_or("").to_owned();
        Some(Case {
            form,
            wave64,
            mode,
            words,
            note,
        })
    }

    pub fn label(&self) -> String {
        let words: Vec<String> = self.words.iter().map(|w| format!("{w:08x}")).collect();
        let note = if self.note.is_empty() {
            String::new()
        } else {
            format!(", {}", self.note)
        };
        format!(
            "{} wave{} mode {:02x}, words {}{note}",
            self.form,
            self.lanes(),
            self.mode,
            words.join(" ")
        )
    }

    pub fn name(&self) -> &str {
        self.form.split(' ').next().unwrap_or("")
    }

    pub fn lanes(&self) -> usize {
        if self.wave64 { 64 } else { 32 }
    }

    fn code(&self) -> Vec<u8> {
        self.words
            .iter()
            .chain([&END])
            .flat_map(|w| w.to_le_bytes())
            .collect()
    }

    pub fn program(&self) -> Result<Program, String> {
        let program = Program::new(&self.code(), self.wave64)
            .map_err(|e| e.to_string())?
            .starting(self.mode);
        if program.insts.len() != 2 || program.insts[0].words != self.words {
            return Err("the words are not exactly one instruction".into());
        }
        Ok(program)
    }
}

pub fn parse_cases(text: &str) -> Result<Vec<Case>, String> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.is_empty() && !l.starts_with('#'))
        .map(|(n, l)| Case::parse(l).ok_or_else(|| format!("line {}: not a case: {l}", n + 1)))
        .collect()
}

/// Every `--only` name that selects none of `names`, the opcode names of the cases that would run.
/// A filter that selects nothing leaves nothing to compare, and nothing compared reads as agreement.
pub fn only_selects(only: &[String], names: &[&str]) -> Result<(), String> {
    let none: Vec<&str> = only
        .iter()
        .map(String::as_str)
        .filter(|o| !names.contains(o))
        .collect();
    if none.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "nothing selected: --only {} matches no case",
            none.join(", --only ")
        ))
    }
}

fn operands(fields: &Fields) -> Vec<Operand> {
    match fields {
        Fields::Sop { dst, src, .. } => dst.iter().chain(src).copied().collect(),
        Fields::Valu(v) => v
            .dst
            .iter()
            .chain(&v.carry)
            .chain(&v.src)
            .copied()
            .collect(),
        _ => Vec::new(),
    }
}

pub fn eligible(inst: &Instruction, fields: &Fields) -> Result<(), &'static str> {
    let Some(name) = inst.name() else {
        return Err("an opcode we cannot name");
    };
    match (inst.encoding, fields) {
        (Encoding::Sopp, _) => {
            if !matches!(name, "s_round_mode" | "s_denorm_mode") {
                return Err("program flow, waits and messages");
            }
        }
        (Encoding::Sop1 | Encoding::Sop2 | Encoding::Sopc, _) => {
            if matches!(
                name,
                "s_getpc_b64"
                    | "s_setpc_b64"
                    | "s_swappc_b64"
                    | "s_rfe_b64"
                    | "s_cbranch_join"
                    | "s_movrels_b32"
                    | "s_movrels_b64"
                    | "s_movreld_b32"
                    | "s_movreld_b64"
                    | "s_set_gpr_idx_idx"
                    | "s_set_gpr_idx_on"
                    | "s_mov_fed_b32"
            ) {
                return Err("program flow and relative addressing");
            }
        }
        (Encoding::Sopk, Fields::Sop { imm, .. }) => {
            let hwreg = imm.unwrap_or(0) & 0x3F;
            if name.starts_with("s_setreg") || name.starts_with("s_getreg") {
                if hwreg != 1 {
                    return Err("hardware registers other than MODE");
                }
            } else if !(name.starts_with("s_movk")
                || name.starts_with("s_cmovk")
                || name.starts_with("s_cmpk")
                || name.starts_with("s_addk")
                || name.starts_with("s_mulk"))
            {
                return Err("program flow, waits and versions");
            }
        }
        (
            Encoding::Vop1 | Encoding::Vop2 | Encoding::Vop3 | Encoding::Vop3p | Encoding::Vopc,
            Fields::Valu(_),
        ) => {
            if name.starts_with("v_interp")
                || name.starts_with("v_movrel")
                || name.starts_with("v_swaprel")
                || name.contains("_lds")
                || matches!(name, "v_nop" | "v_pipeflush" | "v_clrexcp")
            {
                return Err("interpolation, relative addressing and no-ops");
            }
        }
        _ => return Err("memory, exports and interpolation"),
    }
    for op in operands(fields) {
        match op {
            Operand::Scalar { code, .. } if (108..=123).contains(&code) => {
                return Err("trap temporaries");
            }
            Operand::Const(code) if (235..=239).contains(&code) || code == 254 => {
                return Err("apertures and LDS direct");
            }
            Operand::Attr { .. } => return Err("interpolation"),
            _ => {}
        }
    }
    Ok(())
}

fn kind(op: &Operand) -> String {
    match *op {
        Operand::Scalar { code, dwords } => match code {
            VCC => format!("vcc{dwords}"),
            M0 => "m0".into(),
            EXEC => format!("exec{dwords}"),
            125 => "null".into(),
            _ => format!("s{dwords}"),
        },
        Operand::Vector { dwords, .. } => format!("v{dwords}"),
        Operand::Const(c) if (128..=208).contains(&c) => "i".into(),
        Operand::Const(c) if (240..=248).contains(&c) => "f".into(),
        Operand::Const(c) => format!("c{c}"),
        Operand::Literal(_) => "l".into(),
        Operand::Attr { .. } => "a".into(),
    }
}

pub fn shape(inst: &Instruction, fields: &Fields) -> String {
    let mut s = form(inst, fields);
    let ops: Vec<String> = operands(fields).iter().map(kind).collect();
    s.push_str(&format!(" [{}]", ops.join(",")));
    if let Fields::Valu(v) = fields {
        s.push_str(&format!(
            " n{:x}a{:x}h{:x}o{:x}p{:x}m{}c{}",
            v.neg,
            v.abs,
            v.neg_hi,
            v.opsel,
            v.opsel_hi,
            v.omod,
            u8::from(v.clamp)
        ));
        if let Some(w) = v.sdwa {
            s.push_str(&format!(
                " sdwa{}{}{}{}{}",
                w.dst_sel, w.dst_unused, w.src_sel[0], w.src_sel[1], w.sext
            ));
        }
        match v.dpp {
            Some(Dpp::Row {
                ctrl,
                row_mask,
                bank_mask,
                bound_ctrl,
                fi,
            }) => {
                s.push_str(&format!(
                    " dpp{ctrl:x}r{row_mask:x}b{bank_mask:x}{}{}",
                    u8::from(bound_ctrl),
                    u8::from(fi)
                ));
            }
            Some(Dpp::Lanes { sel, fi }) => s.push_str(&format!(" dpp8{sel:x}{}", u8::from(fi))),
            None => {}
        }
    }
    s
}

fn literal_for(name: &str, salt: u64) -> u32 {
    let at = (salt % 1024) as usize;
    match source_kind(name).0 {
        Kind::F32 | Kind::Mix => F32[at % F32.len()],
        Kind::F16 => u32::from(F16[at % F16.len()]),
        Kind::F64Lo | Kind::F64Hi => F64_HI[at % F64_HI.len()],
        _ => INT[at % INT.len()],
    }
}

fn hash(text: &str) -> u64 {
    text.bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3)
    })
}

pub fn canonical(inst: &Instruction, wave64: bool) -> Result<Vec<u32>, &'static str> {
    let code: Vec<u8> = inst
        .words
        .iter()
        .chain([&END])
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let program = Program::new(&code, wave64).ok().ok_or("does not decode alone")?;
    let fields = &program.fields[0];
    let (s, v) = program.used();
    let mut blocks: Vec<u8> = s.iter().filter(|&&c| c < 106).map(|&c| c / 2).collect();
    blocks.dedup();
    let smap = |c: u32| -> u32 {
        if c < 106
            && let Some(rank) = blocks.iter().position(|&b| u32::from(b) == c / 2)
        {
            10 + 2 * rank as u32 + c % 2
        } else {
            c
        }
    };
    let vmap = |r: u32| -> u32 {
        v.iter()
            .position(|&x| u32::from(x) == r)
            .map_or(r, |rank| 3 + rank as u32)
    };
    let src9 = |c: u32| -> u32 {
        if c >= 256 {
            256 + vmap(c - 256)
        } else {
            smap(c)
        }
    };
    let field = |w: u32, at: u32, bits: u32, f: &dyn Fn(u32) -> u32| -> u32 {
        let mask = ((1u64 << bits) - 1) as u32;
        w & !(mask << at) | (f(w >> at & mask) & mask) << at
    };
    let name = inst.name().unwrap_or("");
    let literal = literal_for(name, hash(&shape(inst, fields)));
    let mut w = inst.words.clone();
    match (inst.encoding, fields) {
        (Encoding::Sop2, _) => {
            w[0] = field(field(field(w[0], 0, 8, &smap), 8, 8, &smap), 16, 7, &smap);
            if w[0] & 0xFF == 0xFF || w[0] >> 8 & 0xFF == 0xFF {
                w[1] = literal;
            }
        }
        (Encoding::Sop1, _) => {
            w[0] = field(field(w[0], 0, 8, &smap), 16, 7, &smap);
            if w[0] & 0xFF == 0xFF {
                w[1] = literal;
            }
        }
        (Encoding::Sopc, _) => {
            w[0] = field(field(w[0], 0, 8, &smap), 8, 8, &smap);
            if w[0] & 0xFF == 0xFF || w[0] >> 8 & 0xFF == 0xFF {
                w[1] = literal;
            }
        }
        (Encoding::Sopk, _) => {
            w[0] = field(w[0], 16, 7, &smap);
            if !(name.starts_with("s_setreg") || name.starts_with("s_getreg")) {
                w[0] = w[0] & !0xFFFF | literal & 0xFFFF;
            }
        }
        (Encoding::Sopp, _) => {}
        (Encoding::Vop1 | Encoding::Vop2 | Encoding::Vopc, Fields::Valu(f)) => {
            let scalar_dst = matches!(f.dst, Some(Operand::Scalar { .. }));
            let src0 = w[0] & 0x1FF;
            match src0 {
                0xF9 => {
                    w[1] = if w[1] >> 23 & 1 == 1 {
                        field(w[1], 0, 8, &smap)
                    } else {
                        field(w[1], 0, 8, &vmap)
                    };
                    if inst.encoding == Encoding::Vopc && w[1] >> 15 & 1 == 1 {
                        w[1] = field(w[1], 8, 7, &smap);
                    }
                    if inst.encoding != Encoding::Vop1 {
                        w[0] = if w[1] >> 31 == 1 {
                            field(w[0], 9, 8, &smap)
                        } else {
                            field(w[0], 9, 8, &vmap)
                        };
                    }
                }
                0xFA | 0xE9 | 0xEA => {
                    w[1] = field(w[1], 0, 8, &vmap);
                    if inst.encoding != Encoding::Vop1 {
                        w[0] = field(w[0], 9, 8, &vmap);
                    }
                }
                _ => {
                    w[0] = field(w[0], 0, 9, &src9);
                    if inst.encoding != Encoding::Vop1 {
                        w[0] = field(w[0], 9, 8, &vmap);
                    }
                    if w.len() == 2 {
                        w[1] = literal;
                    }
                }
            }
            if inst.encoding != Encoding::Vopc {
                w[0] = if scalar_dst {
                    field(w[0], 17, 8, &smap)
                } else {
                    field(w[0], 17, 8, &vmap)
                };
            }
        }
        (Encoding::Vop3 | Encoding::Vop3p, Fields::Valu(f)) => {
            w[0] = if matches!(f.dst, Some(Operand::Scalar { .. })) {
                field(w[0], 0, 8, &smap)
            } else {
                field(w[0], 0, 8, &vmap)
            };
            if f.carry.is_some() {
                w[0] = field(w[0], 8, 7, &smap);
            }
            w[1] = field(field(field(w[1], 0, 9, &src9), 9, 9, &src9), 18, 9, &src9);
            if w.len() == 3 {
                w[2] = literal;
            }
        }
        _ => return Err("not an ALU encoding"),
    }
    let code: Vec<u8> = w
        .iter()
        .chain([&END])
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let again = Program::new(&code, wave64).ok().ok_or("the re-encoding does not decode")?;
    if again.insts.len() != 2
        || again.insts[0].words != w
        || shape(&again.insts[0], &again.fields[0]) != shape(inst, fields)
    {
        return Err("the re-encoding changes the form");
    }
    let (s2, v2) = again.used();
    if s2.iter().filter(|&&c| c < 106).count() != s.iter().filter(|&&c| c < 106).count()
        || v2.len() != v.len()
    {
        return Err("the re-encoding changes which registers alias");
    }
    Ok(w)
}

fn rounds_halves(name: &str) -> bool {
    name.contains("16") || name.contains("f64") || name.contains("mix") || name.starts_with("v_pk_")
}

pub fn cases_from(
    programs: impl IntoIterator<Item = (Vec<u8>, bool, u8)>,
) -> (Vec<Case>, BTreeMap<&'static str, u64>) {
    let mut seen = std::collections::BTreeSet::new();
    let mut cases = Vec::new();
    let mut skipped: BTreeMap<&'static str, u64> = BTreeMap::new();
    for (code, wave64, mode) in programs {
        if mode & 0xF3 != FLOAT_MODE {
            continue;
        }
        let Ok(insts) = decode(&code) else { continue };
        for inst in insts {
            let fields = inst.fields(wave64);
            if let Err(why) = eligible(&inst, &fields) {
                *skipped.entry(why).or_default() += 1;
                continue;
            }
            let key = (shape(&inst, &fields), wave64);
            if seen.contains(&key) {
                continue;
            }
            let words = match canonical(&inst, wave64) {
                Ok(w) => w,
                Err(why) => {
                    *skipped.entry(why).or_default() += 1;
                    continue;
                }
            };
            seen.insert(key);
            let name = inst.name().unwrap_or("");
            let case = Case {
                form: form(&inst, &fields),
                wave64,
                mode,
                words: words.clone(),
                note: String::new(),
            };
            let mut made = vec![case.clone()];
            if let Fields::Valu(v) = &fields
                && let Some(sdwa) = v.sdwa
                && matches!(inst.encoding, Encoding::Vop1 | Encoding::Vop2)
                && (4..=5).contains(&sdwa.dst_sel)
                && name.contains("16")
            {
                for unused in 0..3u32 {
                    let mut words = words.clone();
                    words[1] = words[1] & !(0x1F << 8) | 6 << 8 | unused << 11;
                    if seen.insert((format!("{} dword{unused}", shape(&inst, &fields)), wave64)) {
                        made.push(Case {
                            note: format!(
                                "the title's WORD dst_sel turned into DWORD, dst_unused {unused}"
                            ),
                            words,
                            ..case.clone()
                        });
                    }
                }
            }
            for case in made {
                if rounds_halves(name) {
                    let other = if mode == NEAREST {
                        HALVES_TOWARD_ZERO
                    } else {
                        NEAREST
                    };
                    cases.push(Case {
                        mode: other,
                        ..case.clone()
                    });
                }
                cases.push(case);
            }
        }
    }
    cases.extend(omod_f16());
    cases.extend(open_questions());
    cases.sort_by(|a, b| {
        a.form
            .cmp(&b.form)
            .then(a.wave64.cmp(&b.wave64))
            .then(a.mode.cmp(&b.mode))
            .then(a.words.cmp(&b.words))
    });
    (cases, skipped)
}

fn omod_f16() -> Vec<Case> {
    let mut out = Vec::new();
    for (name, sources) in [("v_mul_f16", 2u8), ("v_add_f16", 2), ("v_fma_f16", 3)] {
        let src: Vec<Arg> = (0..sources).map(|k| Arg::V(4 + k)).collect();
        for omod in 1..=3 {
            let mods = Mods {
                omod,
                ..Mods::default()
            };
            let words = assemble(name, Some(Arg::V(3)), &src, mods)
                .unwrap_or_else(|| panic!("{name} with omod does not assemble"));
            let mut case = Case {
                form: String::new(),
                wave64: true,
                mode: FLOAT_MODE,
                words,
                note: "f16 omod, which the title never encodes, on -0 results".into(),
            };
            let program = case
                .program()
                .unwrap_or_else(|e| panic!("{name} with omod does not decode: {e}"));
            case.form = form(&program.insts[0], &program.fields[0]);
            out.push(case);
        }
    }
    out
}

fn open_questions() -> Vec<Case> {
    let plain = Mods::default();
    let wide = |name| {
        (
            name,
            Some(Arg::V(3)),
            vec![Arg::Code(128), Arg::Lit(0x8000_0000)],
            plain,
            "a negative 32-bit literal as a 64-bit source",
        )
    };
    let wide_cmp = |name| {
        (
            name,
            Some(Arg::S(10)),
            vec![Arg::Lit(0x8000_0000), Arg::V(4)],
            plain,
            "a negative 32-bit literal as a 64-bit source",
        )
    };
    let half = |opsel, opsel_hi| {
        let mods = Mods {
            opsel,
            opsel_hi,
            ..plain
        };
        (
            "v_pk_add_f16",
            Some(Arg::V(3)),
            vec![Arg::Code(242), Arg::V(4)],
            mods,
            "an f16 inline constant's high half picked through op_sel",
        )
    };
    let built = [
        (
            "v_fract_f16",
            Some(Arg::V(3)),
            vec![Arg::V(4)],
            plain,
            "f16 fract just below one, which the title never encodes",
        ),
        (
            "v_cmpx_gt_f32",
            Some(Arg::S(10)),
            vec![Arg::V(4), Arg::V(5)],
            plain,
            "VOP3 cmpx with a scalar destination besides EXEC, which the title never encodes",
        ),
        wide("v_lshrrev_b64"),
        wide("v_lshlrev_b64"),
        wide("v_ashrrev_i64"),
        wide_cmp("v_cmp_gt_u64"),
        wide_cmp("v_cmp_gt_i64"),
        half(0b01, 0b00),
        half(0b00, 0b01),
        (
            "v_pk_add_u16",
            Some(Arg::V(3)),
            vec![Arg::Code(193), Arg::V(4)],
            Mods { opsel: 0b01, ..plain },
            "a negative integer inline constant's high half picked through op_sel",
        ),
    ];
    built
        .into_iter()
        .map(|(name, dst, src, mods, note)| {
            let words = assemble(name, dst, &src, mods)
                .unwrap_or_else(|| panic!("{name} does not assemble"));
            let mut case = Case {
                form: String::new(),
                wave64: true,
                mode: FLOAT_MODE,
                words,
                note: note.into(),
            };
            let program = case
                .program()
                .unwrap_or_else(|e| panic!("{name} does not decode: {e}"));
            case.form = form(&program.insts[0], &program.fields[0]);
            case
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub sgprs: Vec<u8>,
    pub vgprs: Vec<u8>,
    pub lanes: usize,
}

impl Layout {
    pub fn of(case: &Case) -> Result<Layout, String> {
        let program = case.program()?;
        let (inst, fields) = (&program.insts[0], &program.fields[0]);
        eligible(inst, fields).map_err(str::to_owned)?;
        let (s, v) = program.used();
        Ok(Layout {
            sgprs: s.into_iter().filter(|&c| c < 106).collect(),
            vgprs: v,
            lanes: case.lanes(),
        })
    }

    pub fn s_bytes(&self) -> usize {
        (SPECIAL + self.sgprs.len()).div_ceil(32) * 128
    }

    pub fn v_at(&self, k: usize) -> usize {
        self.s_bytes() + k * self.lanes * 4
    }

    pub fn half(&self) -> usize {
        (self.s_bytes() + self.vgprs.len() * self.lanes * 4).next_multiple_of(256)
    }

    pub fn slot_of(&self, code: u8) -> Option<usize> {
        self.sgprs
            .iter()
            .position(|&c| c == code)
            .map(|k| SPECIAL + k)
    }
}

fn get(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

struct Free {
    base: u8,
    pair: u8,
    scc: u8,
    mode: u8,
    offset: u8,
    address: u8,
    data: u8,
    vgprs: u16,
}

fn free(layout: &Layout, program: &Program) -> Result<Free, String> {
    let (s, _) = program.used();
    let taken = |c: u8| s.contains(&c);
    let mut pairs = (0u8..104)
        .step_by(2)
        .filter(|&b| !taken(b) && !taken(b + 1));
    let (Some(base), Some(pair)) = (pairs.next(), pairs.next()) else {
        return Err("no two free SGPR pairs".into());
    };
    let mut singles = (0u8..106)
        .filter(|&c| !taken(c) && c != base && c != base + 1 && c != pair && c != pair + 1);
    let (Some(scc), Some(mode)) = (singles.next(), singles.next()) else {
        return Err("no two free SGPRs".into());
    };
    let mut vfree = (0u16..256).filter(|&r| !layout.vgprs.contains(&(r as u8)));
    let (Some(offset), Some(address), Some(data)) = (vfree.next(), vfree.next(), vfree.next())
    else {
        return Err("no three free VGPRs".into());
    };
    let top = layout
        .vgprs
        .iter()
        .map(|&r| u16::from(r) + 1)
        .chain([offset + 1, address + 1, data + 1])
        .max()
        .unwrap_or(1);
    Ok(Free {
        base,
        pair,
        scc,
        mode,
        offset: offset as u8,
        address: address as u8,
        data: data as u8,
        vgprs: top,
    })
}

fn op(name: &str, dst: Option<Arg>, src: &[Arg]) -> Vec<u32> {
    assemble(name, dst, src, Mods::default())
        .unwrap_or_else(|| panic!("the wrapper cannot assemble {name}"))
}

fn s_load(dwords: u32, dst: u8, base: u8, offset: usize) -> Vec<u32> {
    let opcode = if dwords == 2 { 1 } else { 0 };
    vec![
        0xF400_0000 | opcode << 18 | u32::from(dst) << 6 | u32::from(base / 2),
        0x7D << 25 | offset as u32,
    ]
}

fn global_load(dst: u8, address: u8, base: u8) -> Vec<u32> {
    vec![
        0xDC00_8000 | 12 << 18,
        u32::from(dst) << 24 | u32::from(base) << 16 | u32::from(address),
    ]
}

fn global_store(data: u8, address: u8, base: u8) -> Vec<u32> {
    vec![
        0xDC00_8000 | 28 << 18,
        u32::from(base) << 16 | u32::from(data) << 8 | u32::from(address),
    ]
}

const WAIT_ALL: u32 = 0xBF8C_0000;
const NOP7: u32 = 0xBF80_0007;
const WAIT_EXEC_READS: u32 = 0xBFA3_FFE2;
const WAIT_VMEM_READS: u32 = 0xBFA3_FFE3;

pub struct Wrapped {
    pub code: Vec<u32>,
    pub rsrc1: u32,
    pub rsrc2: u32,
}

pub fn wrap(case: &Case, layout: &Layout) -> Result<Wrapped, String> {
    let program = case.program()?;
    let f = free(layout, &program)?;
    let (b, x, t, m) = (f.base, f.pair, f.scc, f.mode);
    let (o, a, d) = (f.offset, f.address, f.data);
    let half = layout.half();
    let mut w: Vec<u32> = Vec::new();
    let address = |w: &mut Vec<u32>, at: usize| {
        w.extend(op(
            "v_add_nc_u32",
            Some(Arg::V(a)),
            &[Arg::Lit(at as u32), Arg::V(o)],
        ))
    };
    if b != 0 {
        w.extend(op("s_mov_b32", Some(Arg::S(b)), &[Arg::S(0)]));
        w.extend(op("s_mov_b32", Some(Arg::S(b + 1)), &[Arg::S(1)]));
    }
    w.extend(op(
        "v_lshlrev_b32",
        Some(Arg::V(o)),
        &[Arg::Code(130), Arg::V(0)],
    ));
    for (k, &r) in layout.vgprs.iter().enumerate() {
        address(&mut w, layout.v_at(k));
        w.extend(global_load(r, a, b));
    }
    for (k, &c) in layout.sgprs.iter().enumerate() {
        w.extend(s_load(1, c, b, (SPECIAL + k) * 4));
    }
    w.extend(s_load(2, x, b, SLOT_VCC * 4));
    w.extend(s_load(1, t, b, SLOT_M0 * 4));
    w.push(WAIT_ALL);
    w.extend(op("s_mov_b64", Some(Arg::S(VCC)), &[Arg::S(x)]));
    w.extend(op("s_mov_b32", Some(Arg::S(M0)), &[Arg::S(t)]));
    w.extend(s_load(2, x, b, SLOT_EXEC * 4));
    w.extend(s_load(1, t, b, SLOT_SCC * 4));
    w.push(WAIT_ALL);
    if case.wave64 {
        w.extend(op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(x)]));
    } else {
        w.extend(op("s_mov_b32", Some(Arg::S(EXEC)), &[Arg::S(x)]));
    }
    w.extend(op("s_cmp_lg_u32", None, &[Arg::S(t), Arg::Code(128)]));
    w.push(WAIT_EXEC_READS);
    w.push(NOP7);
    w.extend(&case.words);
    w.push(NOP7);
    w.extend(op(
        "s_cselect_b32",
        Some(Arg::S(t)),
        &[Arg::Code(129), Arg::Code(128)],
    ));
    w.extend(op(
        "s_getreg_b32",
        Some(Arg::S(m)),
        &[Arg::Code(MODE_HWREG)],
    ));
    w.extend(op("s_mov_b64", Some(Arg::S(x)), &[Arg::S(EXEC)]));
    w.extend(op("s_mov_b32", Some(Arg::S(EXEC)), &[Arg::Code(193)]));
    w.extend(op("s_mov_b32", Some(Arg::S(EXEC + 1)), &[Arg::Code(128)]));
    w.push(NOP7);
    let mut slots: Vec<(usize, u8)> = vec![
        (SLOT_VCC, VCC),
        (SLOT_VCC + 1, VCC + 1),
        (SLOT_M0, M0),
        (SLOT_EXEC, x),
        (SLOT_EXEC + 1, x + 1),
        (SLOT_SCC, t),
        (SLOT_MODE, m),
    ];
    slots.extend(
        layout
            .sgprs
            .iter()
            .enumerate()
            .map(|(k, &c)| (SPECIAL + k, c)),
    );
    let chunks = layout.s_bytes() / 128;
    for chunk in 0..chunks {
        for &(slot, code) in slots.iter().filter(|(s, _)| s / 32 == chunk) {
            w.extend(op(
                "v_writelane_b32",
                Some(Arg::V(d)),
                &[Arg::S(code), Arg::Code(128 + (slot % 32) as u16)],
            ));
        }
        address(&mut w, half + chunk * 128);
        w.extend(global_store(d, a, b));
    }
    w.push(WAIT_VMEM_READS);
    if case.wave64 {
        w.extend(op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::Code(193)]));
    } else {
        w.extend(op("s_mov_b32", Some(Arg::S(EXEC)), &[Arg::Code(193)]));
    }
    w.push(NOP7);
    for (k, &r) in layout.vgprs.iter().enumerate() {
        address(&mut w, half + layout.v_at(k));
        w.extend(global_store(r, a, b));
    }
    w.push(END);
    let granule = if case.wave64 { 4 } else { 8 };
    let vgprs = u32::from(f.vgprs).div_ceil(granule).max(1) - 1;
    let rsrc1 = vgprs | u32::from(case.mode) << 12 | 1 << 21 | 1 << 30;
    Ok(Wrapped {
        code: w,
        rsrc1,
        rsrc2: 2 << 1,
    })
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn word(&mut self) -> u32 {
        self.next() as u32
    }
}

const F32: &[u32] = &[
    0x0000_0000,
    0x8000_0000,
    0x0000_0001,
    0x807F_FFFF,
    0x0080_0000,
    0x8080_0000,
    0x3F80_0000,
    0xBF80_0000,
    0x3F00_0000,
    0x7F7F_FFFF,
    0xFF7F_FFFF,
    0x7F80_0000,
    0xFF80_0000,
    0x7FC0_0000,
    0xFFC0_0000,
    0x7F80_0001,
    0xFF80_0001,
    0x7FA0_0000,
    0x7FFF_FFFF,
    0xFFC1_2345,
    0x4B80_0000,
    0x4F00_0000,
    0xCF00_0000,
    0x4F80_0000,
    0x477F_E000,
    0x477F_F000,
    0x3880_0000,
    0x3380_0000,
    0x4049_0FDB,
    0xC049_0FDB,
    0x3EAA_AAAB,
    0x3F7F_FFFF,
    0x3380_0001,
    0xB880_0000,
];
const F16: &[u16] = &[
    0x0000, 0x8000, 0x0001, 0x8001, 0x03FF, 0x0400, 0x3C00, 0xBC00, 0x3800, 0x7BFF, 0xFBFF, 0x7C00,
    0xFC00, 0x7E00, 0xFE00, 0x7C01, 0x7D00, 0xFE5A, 0x7FFF, 0x3555, 0x4248, 0x5640, 0x3BFF, 0x0200,
];
const F64_HI: &[u32] = &[
    0x0000_0000,
    0x8000_0000,
    0x0000_0001,
    0x000F_FFFF,
    0x0010_0000,
    0x3FF0_0000,
    0xBFF0_0000,
    0x7FEF_FFFF,
    0x7FF0_0000,
    0xFFF0_0000,
    0x7FF8_0000,
    0xFFF8_0000,
    0x7FF0_0001,
    0x41E0_0000,
    0x47EF_FFFF,
    0x380F_FFFF,
    0x3FE0_0000,
    0x4330_0000,
];
const F64_LO: &[u32] = &[
    0x0000_0000,
    0x0000_0001,
    0xFFFF_FFFF,
    0x8000_0000,
    0xE000_0000,
    0x1000_0000,
];
const INT: &[u32] = &[
    0,
    1,
    2,
    3,
    0xFFFF_FFFF,
    0x7FFF_FFFF,
    0x8000_0000,
    0x8000_0001,
    0xFFFF,
    0x1_0000,
    0x8000,
    0x7FFF,
    0xFF,
    0x80,
    31,
    32,
    33,
    63,
    64,
    0xFFFF_FFFE,
    0x5555_5555,
    0xAAAA_AAAA,
    0xFFFF_8000,
    0x00FF_FF00,
    24,
    16,
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    F32,
    F16,
    F64Lo,
    F64Hi,
    Mix,
    Int,
    Junk,
}

fn source_kind(name: &str) -> (Kind, bool) {
    if name.contains("mix") {
        return (Kind::Mix, false);
    }
    match name.rsplit('_').next().unwrap_or("") {
        "f32" => (Kind::F32, false),
        "f16" => (Kind::F16, false),
        "f64" => (Kind::F64Lo, true),
        _ => (Kind::Int, false),
    }
}

fn half(r: &mut Rng) -> u16 {
    match r.below(10) {
        0..=5 => F16[r.below(F16.len())],
        6..=8 => (r.word() as u16 & 0x83FF) | ((5 + r.below(21)) as u16) << 10,
        _ => r.word() as u16,
    }
}

fn value(kind: Kind, r: &mut Rng) -> u32 {
    let pick = r.below(10);
    match kind {
        Kind::F32 => match pick {
            0..=5 => F32[r.below(F32.len())],
            6..=7 => (r.word() & 0x807F_FFFF) | ((100 + r.below(55)) as u32) << 23,
            8 => INT[r.below(INT.len())],
            _ => r.word(),
        },
        Kind::F16 => u32::from(half(r)) | u32::from(half(r)) << 16,
        Kind::Mix => {
            if r.below(2) == 0 {
                value(Kind::F32, r)
            } else {
                value(Kind::F16, r)
            }
        }
        Kind::F64Lo => match pick {
            0..=6 => F64_LO[r.below(F64_LO.len())],
            _ => r.word(),
        },
        Kind::F64Hi => match pick {
            0..=5 => F64_HI[r.below(F64_HI.len())],
            6..=8 => (r.word() & 0x800F_FFFF) | ((900 + r.below(250)) as u32) << 20,
            _ => r.word(),
        },
        Kind::Int => match pick {
            0..=5 => INT[r.below(INT.len())],
            6..=7 => r.word() & 0xFFFF,
            _ => r.word(),
        },
        Kind::Junk => 0xA500_0000 | (r.word() & 0x00FF_FFFF),
    }
}

fn edge(kind: Kind, at: usize) -> u32 {
    match kind {
        Kind::F32 => F32[at % F32.len()],
        Kind::F16 => {
            u32::from(F16[at % F16.len()]) | u32::from(F16[(at / F16.len() + at) % F16.len()]) << 16
        }
        Kind::Mix => {
            if at.is_multiple_of(2) {
                F32[at / 2 % F32.len()]
            } else {
                edge(Kind::F16, at / 2)
            }
        }
        Kind::F64Lo => F64_LO[at % F64_LO.len()],
        Kind::F64Hi => F64_HI[at % F64_HI.len()],
        Kind::Int => INT[at % INT.len()],
        Kind::Junk => 0xA500_0000 | (at as u32 & 0xFF) << 8,
    }
}

fn kinds(case: &Case) -> Result<BTreeMap<(bool, u8), Kind>, String> {
    let program = case.program()?;
    let (inst, fields) = (&program.insts[0], &program.fields[0]);
    let (kind, wide) = source_kind(inst.name().unwrap_or(""));
    let mut out = BTreeMap::new();
    let sources: Vec<Operand> = match fields {
        Fields::Sop { dst, src, .. } => {
            let mut s = src.clone();
            if inst.encoding == Encoding::Sopk {
                s.extend(dst);
            }
            s
        }
        Fields::Valu(v) => v.src.clone(),
        _ => Vec::new(),
    };
    for op in sources {
        let (vector, reg, dwords) = match op {
            Operand::Scalar { code, dwords } => (false, code, dwords),
            Operand::Vector { reg, dwords } => (true, reg, dwords),
            _ => continue,
        };
        for k in 0..dwords {
            let each = if wide && dwords == 2 {
                if k == 0 { Kind::F64Lo } else { Kind::F64Hi }
            } else {
                kind
            };
            out.entry((vector, reg.wrapping_add(k))).or_insert(each);
        }
    }
    Ok(out)
}

pub fn groups(case: &Case) -> usize {
    if case.name().starts_with("s_") { 16 } else { 4 }
}

fn seed(case: &Case, group: usize) -> u64 {
    case.line().bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3)
    }) ^ (group as u64).wrapping_mul(0x9E37_79B9)
}

pub fn input(case: &Case, layout: &Layout, group: usize) -> Result<Vec<u8>, String> {
    let kinds = kinds(case)?;
    let mut r = Rng(seed(case, group));
    let mut b = vec![0u8; layout.half()];
    let lanes = layout.lanes;
    let all = if lanes == 64 {
        u64::MAX
    } else {
        u64::from(u32::MAX)
    };
    let exec = if case.name().starts_with("s_") {
        if group % 4 == 3 { r.next() & all } else { all }
    } else {
        match group % 4 {
            0 | 1 => all,
            2 => (r.next() | 1) & all,
            _ => 0x5555_5555_5555_5554 & all,
        }
    };
    let vcc = r.next() & all;
    put(&mut b, SLOT_VCC * 4, vcc as u32);
    put(&mut b, (SLOT_VCC + 1) * 4, (vcc >> 32) as u32);
    put(&mut b, SLOT_M0 * 4, value(Kind::Int, &mut r));
    put(&mut b, SLOT_EXEC * 4, exec as u32);
    put(&mut b, (SLOT_EXEC + 1) * 4, (exec >> 32) as u32);
    put(&mut b, SLOT_SCC * 4, (group & 1) as u32);
    for (k, &c) in layout.sgprs.iter().enumerate() {
        let kind = kinds.get(&(false, c)).copied().unwrap_or(Kind::Junk);
        let v = if group.is_multiple_of(2) {
            edge(kind, group / 2 + k * 5)
        } else {
            value(kind, &mut r)
        };
        put(&mut b, (SPECIAL + k) * 4, v);
    }
    for (k, &v) in layout.vgprs.iter().enumerate() {
        let kind = kinds.get(&(true, v)).copied().unwrap_or(Kind::Junk);
        for lane in 0..lanes {
            let x = if group == 0 {
                edge(kind, lane + k * 7)
            } else {
                value(kind, &mut r)
            };
            put(&mut b, layout.v_at(k) + lane * 4, x);
        }
    }
    Ok(b)
}

struct NoMemory;

impl Host for NoMemory {
    fn read(&mut self, _addr: u64, _out: &mut [u8]) -> bool {
        false
    }

    fn writable(&mut self, _addr: u64, _len: usize) -> bool {
        false
    }
}

pub struct Reference {
    pub out: Vec<u8>,
    pub taint: Vec<u8>,
    pub refused: Option<String>,
}

pub fn reference(case: &Case, layout: &Layout, input: &[u8]) -> Result<Reference, String> {
    let program = case.program()?;
    let mut wave = Wave::new(0);
    wave.s[usize::from(VCC)] = get(input, SLOT_VCC * 4);
    wave.s[usize::from(VCC) + 1] = get(input, (SLOT_VCC + 1) * 4);
    wave.s[usize::from(M0)] = get(input, SLOT_M0 * 4);
    wave.s[usize::from(EXEC)] = get(input, SLOT_EXEC * 4);
    wave.s[usize::from(EXEC) + 1] = get(input, (SLOT_EXEC + 1) * 4);
    wave.scc = get(input, SLOT_SCC * 4) != 0;
    for (k, &c) in layout.sgprs.iter().enumerate() {
        wave.s[usize::from(c)] = get(input, (SPECIAL + k) * 4);
    }
    for (k, &v) in layout.vgprs.iter().enumerate() {
        for (lane, value) in wave.v[usize::from(v)][..layout.lanes].iter_mut().enumerate() {
            *value = get(input, layout.v_at(k) + lane * 4);
        }
    }
    let mut host = NoMemory;
    let mut machine = Machine::new(&program, wave, &mut host);
    let refused = machine.run().err().map(|t| t.to_string());
    let wave = &machine.wave;
    let mut out = vec![0u8; layout.half()];
    let mut taint = vec![0u8; layout.half() / 4];
    let mut set = |at: usize, v: u32, t: u8| {
        put(&mut out, at, v);
        taint[at / 4] = t;
    };
    for (slot, code) in [
        (SLOT_VCC, VCC),
        (SLOT_VCC + 1, VCC + 1),
        (SLOT_M0, M0),
        (SLOT_EXEC, EXEC),
        (SLOT_EXEC + 1, EXEC + 1),
    ] {
        set(
            slot * 4,
            wave.s[usize::from(code)],
            wave.st[usize::from(code)],
        );
    }
    set(SLOT_SCC * 4, u32::from(wave.scc), wave.scc_t);
    set(SLOT_MODE * 4, u32::from(wave.float_mode), 0);
    for (k, &c) in layout.sgprs.iter().enumerate() {
        set(
            (SPECIAL + k) * 4,
            wave.s[usize::from(c)],
            wave.st[usize::from(c)],
        );
    }
    for (k, &v) in layout.vgprs.iter().enumerate() {
        for lane in 0..layout.lanes {
            set(
                layout.v_at(k) + lane * 4,
                wave.v[usize::from(v)][lane],
                wave.vt[usize::from(v)][lane],
            );
        }
    }
    Ok(Reference {
        out,
        taint,
        refused,
    })
}

struct Block<'a> {
    bytes: &'a mut [u8],
}

impl Host for Block<'_> {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        let Some(at) = addr.checked_sub(BLOCK_ADDRESS).map(|a| a as usize) else {
            return false;
        };
        let Some(src) = self.bytes.get(at..at + out.len()) else {
            return false;
        };
        out.copy_from_slice(src);
        true
    }

    fn writable(&mut self, addr: u64, len: usize) -> bool {
        addr.checked_sub(BLOCK_ADDRESS)
            .is_some_and(|at| (at as usize + len) <= self.bytes.len())
    }
}

pub fn interpret_wrapped(
    case: &Case,
    layout: &Layout,
    wrapped: &Wrapped,
    block: &mut [u8],
) -> Result<(), String> {
    let code: Vec<u8> = wrapped.code.iter().flat_map(|w| w.to_le_bytes()).collect();
    let program = Program::new(&code, case.wave64)
        .map_err(|e| e.to_string())?
        .starting(case.mode);
    let mut wave = Wave::new(0);
    wave.s[0] = BLOCK_ADDRESS as u32;
    wave.s[1] = (BLOCK_ADDRESS >> 32) as u32;
    wave.s[usize::from(EXEC)] = u32::MAX;
    wave.s[usize::from(EXEC) + 1] = if case.wave64 { u32::MAX } else { 0 };
    wave.v[0] = std::array::from_fn(|lane| lane as u32);
    let mut host = Block { bytes: block };
    let mut machine = Machine::new(&program, wave, &mut host);
    machine.run().map_err(|t| t.to_string())?;
    let mode = machine.wave.float_mode;
    let writes: Vec<(u64, u8)> = machine
        .fx
        .writes
        .iter()
        .map(|(&a, &(byte, _, _))| (a, byte))
        .collect();
    for (addr, byte) in writes {
        block[(addr - BLOCK_ADDRESS) as usize] = byte;
    }
    put(block, layout.half() + SLOT_MODE * 4, u32::from(mode));
    Ok(())
}

pub struct Runner {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    pub info: String,
}

impl Runner {
    pub fn start(path: &str, device: Option<&str>) -> Result<Runner, String> {
        let mut command = Command::new(path);
        if let Some(d) = device {
            command.args(["--device", d]);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("cannot start {path}: {e}"))?;
        let stdin = child.stdin.take().ok_or("no runner stdin")?;
        let mut stdout = child.stdout.take().ok_or("no runner stdout")?;
        let mut head = [0u8; 8];
        stdout
            .read_exact(&mut head)
            .map_err(|e| format!("the runner stopped before it greeted: {e}"))?;
        if &head[..4] != b"SILI" {
            return Err("the runner sent a bad greeting".into());
        }
        let mut info = vec![0u8; u32::from_le_bytes(head[4..].try_into().unwrap()) as usize];
        stdout.read_exact(&mut info).map_err(|e| e.to_string())?;
        Ok(Runner {
            child,
            stdin,
            stdout,
            info: String::from_utf8_lossy(&info).into_owned(),
        })
    }

    pub fn run(
        &mut self,
        wrapped: &Wrapped,
        wave64: bool,
        blocks: usize,
        data: &[u8],
    ) -> Result<Vec<u8>, String> {
        let block = data.len() / blocks;
        let header = [
            wrapped.code.len() as u32,
            wrapped.rsrc1,
            wrapped.rsrc2,
            0,
            u32::from(wave64),
            blocks as u32,
            block as u32,
            0,
        ];
        let mut msg: Vec<u8> = header
            .iter()
            .chain(&wrapped.code)
            .flat_map(|w| w.to_le_bytes())
            .collect();
        msg.extend_from_slice(data);
        self.stdin
            .write_all(&msg)
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("the runner is gone: {e}"))?;
        let mut out = vec![0u8; data.len()];
        self.stdout.read_exact(&mut out).map_err(|e| {
            let status = self.child.wait().map(|s| s.to_string()).unwrap_or_default();
            format!("the dispatch failed, hung or reset the card (runner {status}): {e}")
        })?;
        Ok(out)
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Record {
    pub case: Case,
    pub layout: Layout,
    pub groups: Vec<(Vec<u8>, Vec<u8>)>,
}

pub struct Fixture {
    pub info: String,
    pub records: Vec<Record>,
}

const MAGIC: &[u8; 8] = b"SILICON1";

fn push_bytes(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let s = self
            .b
            .get(self.at..self.at + n)
            .ok_or("the fixture ends early")?;
        self.at += n;
        Ok(s)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.u32()? as usize;
        self.take(n)
    }
}

impl Fixture {
    pub fn encode(&self) -> Vec<u8> {
        let mut raw = MAGIC.to_vec();
        push_bytes(&mut raw, self.info.as_bytes());
        raw.extend_from_slice(&(self.records.len() as u32).to_le_bytes());
        for r in &self.records {
            push_bytes(&mut raw, r.case.line().as_bytes());
            push_bytes(&mut raw, &r.layout.sgprs);
            push_bytes(&mut raw, &r.layout.vgprs);
            raw.extend_from_slice(&(r.groups.len() as u32).to_le_bytes());
            for (i, o) in &r.groups {
                push_bytes(&mut raw, i);
                push_bytes(&mut raw, o);
            }
        }
        let mut buf = vec![0u8; zlib_rs::compress_bound(raw.len()) + 64];
        let config = zlib_rs::DeflateConfig {
            window_bits: 31,
            ..zlib_rs::DeflateConfig::new(9)
        };
        let (gz, rc) = zlib_rs::compress_slice(&mut buf, &raw, config);
        assert_eq!(rc, zlib_rs::ReturnCode::Ok, "gzip failed");
        gz.to_vec()
    }

    pub fn decode(gz: &[u8]) -> Result<Fixture, String> {
        let size = gz
            .len()
            .checked_sub(4)
            .map(|at| u32::from_le_bytes(gz[at..].try_into().unwrap()) as usize)
            .ok_or("not a fixture")?;
        let mut raw = vec![0u8; size];
        let (raw, rc) =
            zlib_rs::decompress_slice(&mut raw, gz, zlib_rs::InflateConfig { window_bits: 31 });
        if rc != zlib_rs::ReturnCode::Ok {
            return Err(format!("not a gzip fixture ({rc:?})"));
        }
        let mut c = Cursor { b: raw, at: 0 };
        if c.take(8)? != MAGIC {
            return Err("not a silicon fixture".into());
        }
        let info = String::from_utf8_lossy(c.bytes()?).into_owned();
        let n = c.u32()? as usize;
        let mut records = Vec::with_capacity(n);
        for _ in 0..n {
            let line = String::from_utf8_lossy(c.bytes()?).into_owned();
            let case = Case::parse(&line).ok_or_else(|| format!("bad case in fixture: {line}"))?;
            let sgprs = c.bytes()?.to_vec();
            let vgprs = c.bytes()?.to_vec();
            let layout = Layout {
                sgprs,
                vgprs,
                lanes: case.lanes(),
            };
            let g = c.u32()? as usize;
            let mut groups = Vec::with_capacity(g);
            for _ in 0..g {
                groups.push((c.bytes()?.to_vec(), c.bytes()?.to_vec()));
            }
            records.push(Record {
                case,
                layout,
                groups,
            });
        }
        Ok(Fixture { info, records })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    Same,
    Approximate,
    NanBits,
    Differs,
}

pub struct Finding {
    pub verdict: Verdict,
    pub group: usize,
    pub what: String,
    pub card: u32,
    pub ours: u32,
    pub lane: Option<usize>,
}

fn nan32(v: u32) -> bool {
    v & 0x7F80_0000 == 0x7F80_0000 && v & 0x007F_FFFF != 0
}

fn nan16(v: u16) -> bool {
    v & 0x7C00 == 0x7C00 && v & 0x03FF != 0
}

fn both_nan(card: u32, ours: u32) -> bool {
    (nan32(card) && nan32(ours))
        || ((card as u16 == ours as u16 || (nan16(card as u16) && nan16(ours as u16)))
            && ((card >> 16) as u16 == (ours >> 16) as u16
                || (nan16((card >> 16) as u16) && nan16((ours >> 16) as u16))))
}

/// A group our interpreter refuses is left out of the comparison, its registers being where the
/// interpreter stopped; the record's other groups are compared all the same.
pub struct Judged {
    pub refused: Option<(usize, String)>,
    pub compared: u64,
    pub findings: Vec<Finding>,
}

pub fn judge(record: &Record) -> Result<Judged, String> {
    judge_by(record, |_, input| {
        reference(&record.case, &record.layout, input)
    })
}

fn judge_by(
    record: &Record,
    mut run: impl FnMut(usize, &[u8]) -> Result<Reference, String>,
) -> Result<Judged, String> {
    let (case, layout) = (&record.case, &record.layout);
    let mut compared = 0;
    let mut findings = Vec::new();
    let mut refused: Option<(usize, String)> = None;
    for (g, (input, card)) in record.groups.iter().enumerate() {
        let r = run(g, input)?;
        if let Some(why) = r.refused {
            refused.get_or_insert((0, why)).0 += 1;
            continue;
        }
        let mut look = |at: usize, what: String, lane: Option<usize>, mask: u32| {
            let (c, o) = (get(card, at) & mask, get(&r.out, at) & mask);
            compared += 1;
            if c == o {
                return;
            }
            let t = r.taint[at / 4];
            let verdict = if t & (APPROX | OPAQUE) != 0 {
                Verdict::Approximate
            } else if both_nan(c, o) || t & NAN != 0 && both_nan(c, o) {
                Verdict::NanBits
            } else {
                Verdict::Differs
            };
            findings.push(Finding {
                verdict,
                group: g,
                what,
                card: c,
                ours: o,
                lane,
            });
        };
        let wide = case.wave64;
        look(SLOT_VCC * 4, "vcc_lo".into(), None, u32::MAX);
        if wide {
            look((SLOT_VCC + 1) * 4, "vcc_hi".into(), None, u32::MAX);
        }
        look(SLOT_M0 * 4, "m0".into(), None, u32::MAX);
        look(SLOT_EXEC * 4, "exec_lo".into(), None, u32::MAX);
        if wide {
            look((SLOT_EXEC + 1) * 4, "exec_hi".into(), None, u32::MAX);
        }
        look(SLOT_SCC * 4, "scc".into(), None, u32::MAX);
        look(SLOT_MODE * 4, "mode".into(), None, 0xFF);
        for (k, &c) in layout.sgprs.iter().enumerate() {
            look((SPECIAL + k) * 4, format!("s{c}"), None, u32::MAX);
        }
        for (k, &v) in layout.vgprs.iter().enumerate() {
            for lane in 0..layout.lanes {
                look(
                    layout.v_at(k) + lane * 4,
                    format!("v{v}"),
                    Some(lane),
                    u32::MAX,
                );
            }
        }
    }
    Ok(Judged {
        refused,
        compared,
        findings,
    })
}

#[derive(Default)]
pub struct Form {
    pub cases: usize,
    pub compared: u64,
    pub verdicts: [u64; 4],
    pub worst: Option<(Verdict, String)>,
    pub refused: Option<String>,
}

pub const CLASSES: [&str; 5] = ["SAME", "APPROX", "NAN", "DIFF", "REFUSED"];

impl Form {
    pub fn add(&mut self, record: &Record, judged: Result<Judged, String>) {
        self.cases += 1;
        let judged = match judged {
            Ok(j) => j,
            Err(e) => {
                self.refused.get_or_insert(format!("cannot replay: {e}"));
                return;
            }
        };
        if let Some((n, why)) = &judged.refused {
            self.refused.get_or_insert(format!(
                "our interpreter refuses {n} of {} groups of {}: {why}",
                record.groups.len(),
                record.case.label()
            ));
        }
        self.compared += judged.compared;
        self.verdicts[Verdict::Same as usize] += judged.compared - judged.findings.len() as u64;
        for f in &judged.findings {
            self.verdicts[f.verdict as usize] += 1;
        }
        if let Some(f) = judged.findings.iter().max_by_key(|f| f.verdict)
            && self.worst.as_ref().is_none_or(|(v, _)| f.verdict > *v)
        {
            let lane = f.lane.map(|l| format!(" lane {l}")).unwrap_or_default();
            self.worst = Some((
                f.verdict,
                format!(
                    "{} group {}{lane}: card {:08x}, ours {:08x}; {}; inputs {}",
                    f.what,
                    f.group,
                    f.card,
                    f.ours,
                    record.case.label(),
                    inputs_at(record, f.group, f.lane)
                ),
            ));
        }
    }

    pub fn differs(&self) -> bool {
        self.verdicts[Verdict::Differs as usize] > 0
    }

    /// An index into `CLASSES`. A register that differs outranks a refusal: what was compared
    /// and differs is a finding whatever else the interpreter refused.
    pub fn class(&self) -> usize {
        if self.differs() {
            3
        } else if self.refused.is_some() {
            4
        } else if self.verdicts[Verdict::NanBits as usize] > 0 {
            2
        } else if self.verdicts[Verdict::Approximate as usize] > 0 {
            1
        } else {
            0
        }
    }
}

pub fn inputs_at(record: &Record, group: usize, lane: Option<usize>) -> String {
    let (layout, input) = (&record.layout, &record.groups[group].0);
    let mut s = format!(
        "exec {:08x}{:08x} vcc {:08x}{:08x} scc {} m0 {:08x}",
        get(input, (SLOT_EXEC + 1) * 4),
        get(input, SLOT_EXEC * 4),
        get(input, (SLOT_VCC + 1) * 4),
        get(input, SLOT_VCC * 4),
        get(input, SLOT_SCC * 4),
        get(input, SLOT_M0 * 4)
    );
    for (k, &c) in layout.sgprs.iter().enumerate() {
        s.push_str(&format!(" s{c} {:08x}", get(input, (SPECIAL + k) * 4)));
    }
    if let Some(lane) = lane {
        for (k, &v) in layout.vgprs.iter().enumerate() {
            s.push_str(&format!(
                " v{v} {:08x}",
                get(input, layout.v_at(k) + lane * 4)
            ));
        }
    }
    s
}
