use super::SpirvError;
use super::cfg::Cfg;
use crate::gfx10::{Fields, Instruction};

const KEPT: u64 = 0x30;
const HW_REG_MODE: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatModeRoute {
    Header,
    DenormMode { offset: usize },
    SetReg { offset: usize },
    SetRegFromSgpr { offset: usize },
}

fn written(at: u32, size: u32, value: u32) -> u64 {
    u64::from(value) << at & ((1u64 << size) - 1) << at
}

fn hwreg(field: u16) -> (u16, u32, u32) {
    (field & 0x3F, u32::from(field >> 6 & 0x1F), u32::from(field >> 11) + 1)
}

fn route(inst: &Instruction) -> Option<FloatModeRoute> {
    let offset = inst.offset;
    match (inst.name()?, inst.fields(false)) {
        ("s_denorm_mode", Fields::Sopp { imm }) => {
            (written(4, 4, u32::from(imm)) & KEPT != 0).then_some(FloatModeRoute::DenormMode { offset })
        }
        (name @ ("s_setreg_imm32_b32" | "s_setreg_b32"), Fields::Sop { imm: Some(field), .. }) => {
            let (id, at, size) = hwreg(field);
            if id != HW_REG_MODE {
                None
            } else if name == "s_setreg_b32" {
                // The SGPR's value is not known here, so any write reaching bits 4-5 is refused.
                (written(at, size, u32::MAX) & KEPT != 0).then_some(FloatModeRoute::SetRegFromSgpr { offset })
            } else {
                let value = inst.words.get(1).copied().unwrap_or(0);
                (written(at, size, value) & KEPT != 0).then_some(FloatModeRoute::SetReg { offset })
            }
        }
        _ => None,
    }
}

fn kept_from_start(float_mode: u8) -> bool {
    u64::from(float_mode) & KEPT != 0
}

pub fn unsupported_float_mode(insts: &[Instruction], float_mode: u8) -> Option<FloatModeRoute> {
    if kept_from_start(float_mode) {
        return Some(FloatModeRoute::Header);
    }
    first(insts).map(|(_, route)| route)
}

fn first<'a>(insts: impl IntoIterator<Item = &'a Instruction>) -> Option<(&'a Instruction, FloatModeRoute)> {
    insts.into_iter().find_map(|inst| Some((inst, route(inst)?)))
}

pub(super) fn refuse_start(code: &[u8], float_mode: u8) -> Result<(), SpirvError> {
    if !kept_from_start(float_mode) {
        return Ok(());
    }
    Err(SpirvError::Lowering(format!(
        "RSRC1 FLOAT_MODE {float_mode:#04x}: single precision denormals kept (program {:08x})",
        super::program_id(code)
    )))
}

pub(super) fn refuse(code: &[u8], cfg: &Cfg) -> Result<(), SpirvError> {
    let Some((inst, _)) = first(cfg.blocks.iter().flat_map(|b| &b.insts)) else {
        return Ok(());
    };
    let program = super::program_id(code);
    let name = inst.name().unwrap_or("?");
    let opcode = match inst.fields(false) {
        Fields::Sopp { imm } => format!("{name} {imm:#x}: single precision denormals kept"),
        Fields::Sop { imm: Some(field), src, .. } => {
            let (_, at, size) = hwreg(field);
            match (name, src.first()) {
                ("s_setreg_b32", Some(reg)) => format!(
                    "{name} hwreg(MODE, {at}, {size}), {reg}: single precision denormals written from a register, \
                     which may keep them"
                ),
                _ => format!(
                    "{name} hwreg(MODE, {at}, {size}), {:#x}: single precision denormals kept",
                    inst.words.get(1).copied().unwrap_or(0)
                ),
            }
        }
        _ => format!("{name}: single precision denormals kept"),
    };
    Err(SpirvError::UnsupportedOpcode { offset: inst.offset, opcode: format!("{opcode} (program {program:08x})") })
}
