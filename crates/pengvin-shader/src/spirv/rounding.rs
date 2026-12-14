//! MODE bits 2-3 (0 nearest even, 3 toward zero) are written with constants around 16-bit code, so each
//! instruction's field is known without running the program.

use super::cfg::{Cfg, Terminator};
use crate::gfx10::{Fields, Instruction};

const HW_REG_MODE: u32 = 1;

/// Excludes exact results, `v_cvt_pkrtz_f16_f32` (toward zero whatever MODE holds) and `v_interp_p1ll/p1lv_f16` (an f32 for `p2`).
pub fn rounds_by_mode(name: &str) -> bool {
    let result = match name.strip_prefix("v_cvt_").or_else(|| name.strip_prefix("s_cvt_")) {
        Some(rest) => rest.trim_start_matches("pk_").trim_start_matches("pkrtz_").split('_').next().unwrap_or(""),
        None => name.rsplit('_').next().unwrap_or(""),
    };
    matches!(result, "f16" | "f64")
        && !name.contains("pkrtz")
        && !name.starts_with("v_interp_p1")
        && name != "v_pack_b32_f16"
        && !["_cmp", "_min", "_max", "_med3", "_floor", "_ceil", "_trunc", "_rndne", "_fract", "_frexp"].iter().any(|exact| name.contains(exact))
}

pub fn follows(name: &str) -> bool {
    matches!(
        name,
        "v_cvt_f16_f32"
            | "v_cvt_f16_i16"
            | "v_cvt_f16_u16"
            | "v_fma_mixlo_f16"
            | "v_fma_mixhi_f16"
            | "v_add_f16"
            | "v_sub_f16"
            | "v_subrev_f16"
            | "v_mul_f16"
            | "v_fma_f16"
            | "v_mad_f16"
            | "v_fmaak_f16"
            | "v_madak_f16"
            | "v_fmamk_f16"
            | "v_madmk_f16"
            | "v_fmac_f16"
            | "v_mac_f16"
            | "v_pk_add_f16"
            | "v_pk_mul_f16"
            | "v_pk_fma_f16"
            | "v_pk_fmac_f16"
    )
}

fn scaled(inst: &Instruction) -> bool {
    let exact = |name: &str| {
        matches!(name.rsplit('_').next(), Some("f16" | "f64")) && ["_min", "_max", "_med3", "_floor", "_ceil", "_trunc", "_rndne", "_fract", "_frexp_mant"].iter().any(|exact| name.contains(exact))
    };
    inst.name().is_some_and(exact) && matches!(inst.fields(false), Fields::Valu(v) if v.omod != 0)
}

fn rounds(inst: &Instruction) -> Option<&'static str> {
    inst.name().filter(|name| rounds_by_mode(name) || scaled(inst))
}

fn followed(inst: &Instruction) -> bool {
    inst.name().is_some_and(|name| follows(name) || name.ends_with("_f16") && scaled(inst))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rounds {
    Host,
    NearestSub,
    TowardZero,
    ByVariable,
}

fn step(inst: &Instruction, before: Option<u8>) -> Option<u8> {
    let word = inst.words.first().copied().unwrap_or(0);
    match inst.name() {
        Some("s_round_mode") => Some((word >> 2 & 3) as u8),
        Some(name @ ("s_setreg_imm32_b32" | "s_setreg_b32")) if word & 0x3F == HW_REG_MODE => {
            let (at, size) = (word >> 6 & 0x1F, (word >> 11 & 0x1F) + 1);
            let mask = (if size >= 32 { u32::MAX } else { (1 << size) - 1 }) << at;
            if mask & 0xC == 0 {
                return before;
            }
            let value = match (name, inst.words.get(1)) {
                ("s_setreg_imm32_b32", Some(&value)) => value,
                _ => return None,
            };
            let new = ((value << at & mask) >> 2 & 3) as u8;
            let keep = (!mask >> 2 & 3) as u8;
            if keep == 0 { Some(new) } else { before.map(|b| b & keep | new & !keep) }
        }
        _ => before,
    }
}

/// `None` where paths disagree, a write is not a constant, the block is reached by an unseen jump, or a call returns to it.
pub(crate) fn before_each(cfg: &Cfg, float_mode: u8) -> Vec<Vec<Option<u8>>> {
    let mut entry: Vec<Option<Option<u8>>> = vec![None; cfg.blocks.len()];
    if !cfg.blocks.is_empty() {
        entry[0] = Some(Some(float_mode >> 2 & 3));
    }
    let mut work: Vec<usize> = (0..cfg.blocks.len()).collect();
    while let Some(b) = work.pop() {
        let Some(mut state) = entry[b] else {
            continue;
        };
        for inst in &cfg.blocks[b].insts {
            state = step(inst, state);
        }
        let back = match cfg.blocks[b].term {
            Terminator::Call { ret_block, .. } => Some(ret_block),
            _ => None,
        };
        for next in cfg.successors(b) {
            if next >= cfg.blocks.len() {
                continue;
            }
            let state = if back == Some(next) { None } else { state };
            let merged = match entry[next] {
                None => state,
                Some(old) if old == state => continue,
                Some(_) => None,
            };
            if entry[next] != Some(merged) {
                entry[next] = Some(merged);
                work.push(next);
            }
        }
    }
    cfg.blocks
        .iter()
        .zip(entry)
        .map(|(block, entry)| {
            let mut state = entry.unwrap_or(None);
            block
                .insts
                .iter()
                .map(|inst| {
                    let before = state;
                    state = step(inst, state);
                    before
                })
                .collect()
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HalfRounding {
    Nearest,
    TowardZero,
    /// Mixed or unknown: the host stays to nearest and followed results round by the field before them; `left` stay nearest by offset.
    Kept { left: Vec<(usize, &'static str)> },
}

pub(crate) fn by_instruction(cfg: &Cfg, float_mode: u8) -> std::collections::HashMap<usize, Rounds> {
    each(cfg, float_mode)
        .into_iter()
        // P2 uses the local field on the per-vertex path; native linked halves without barycentrics follow the host mode.
        .filter(|&(inst, name, _)| followed(inst) || name == "v_interp_p2_f16")
        .map(|(inst, _, field)| {
            let rounds = match field {
                Some(3) => Rounds::TowardZero,
                None => Rounds::ByVariable,
                Some(_) => Rounds::Host,
            };
            (inst.offset, rounds)
        })
        .collect()
}

fn each(cfg: &Cfg, float_mode: u8) -> Vec<(&Instruction, &'static str, Option<u8>)> {
    let fields = before_each(cfg, float_mode);
    cfg.blocks
        .iter()
        .zip(fields)
        .flat_map(|(block, fields)| block.insts.iter().zip(fields))
        .filter_map(|(inst, field)| rounds(inst).map(|name| (inst, name, field)))
        .collect()
}

pub(crate) fn rounded(cfg: &Cfg, float_mode: u8) -> Vec<(usize, &'static str, Option<u8>)> {
    each(cfg, float_mode).into_iter().map(|(inst, name, field)| (inst.offset, name, field)).collect()
}

pub(crate) fn of(cfg: &Cfg, float_mode: u8) -> HalfRounding {
    let rounded = each(cfg, float_mode);
    if rounded.iter().all(|&(.., field)| field == Some(0)) {
        HalfRounding::Nearest
    } else if rounded.iter().all(|&(.., field)| field == Some(3)) {
        HalfRounding::TowardZero
    } else {
        let mut left: Vec<(usize, &'static str)> =
            rounded.into_iter().filter(|&(inst, _, field)| field != Some(0) && !(followed(inst) && matches!(field, Some(3) | None))).map(|(inst, name, _)| (inst.offset, name)).collect();
        left.sort_unstable();
        HalfRounding::Kept { left }
    }
}

pub(crate) fn execution(
    cfg: &Cfg,
    float_mode: u8,
    host_can_use_rtz: bool,
) -> (bool, std::collections::HashMap<usize, Rounds>) {
    // Clipping may introduce vertices: keep linked P2 on the host when all P2s are RTZ and only unscaled subtractions need nearest.
    let ops = each(cfg, float_mode);
    let nearest_sub = |inst: &Instruction, name, mode| {
        matches!(name, "v_sub_f16" | "v_subrev_f16") && mode == Some(0)
            && matches!(inst.fields(false), Fields::Valu(v) if v.omod == 0)
    };
    if host_can_use_rtz
        && ops.iter().any(|&(_, name, mode)| name == "v_interp_p2_f16" && mode == Some(3))
        && ops.iter().any(|&(inst, name, mode)| nearest_sub(inst, name, mode))
        && ops.iter().all(|&(inst, name, mode)| (name == "v_interp_p2_f16" && mode == Some(3)) || nearest_sub(inst, name, mode))
    {
        let local = ops.into_iter().filter(|&(_, _, mode)| mode == Some(0))
            .map(|(inst, _, _)| (inst.offset, Rounds::NearestSub)).collect();
        return (true, local);
    }
    let rounding = of(cfg, float_mode);
    let host_rtz = rounding == HalfRounding::TowardZero && host_can_use_rtz;
    let local = if host_rtz || rounding == HalfRounding::Nearest {
        std::collections::HashMap::new()
    } else {
        by_instruction(cfg, float_mode)
    };
    (host_rtz, local)
}
