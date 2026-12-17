use crate::{format::Rows, schema};
use iced_x86::{Decoder, DecoderOptions, FastFormatter, FlowControl, InstructionInfoFactory, OpAccess};

pub fn decode(code: &[(u32, u64, [u8; 15])]) -> Rows {
    let mut rows = Rows::new(&schema::INSTRUCTIONS);
    let mut factory = InstructionInfoFactory::new();
    let mut formatter = FastFormatter::new();
    let mut text = String::new();
    for &(frame, pc, bytes) in code {
        let instruction = Decoder::with_ip(64, &bytes, pc, DecoderOptions::NONE).decode();
        if instruction.is_invalid() {
            continue;
        }
        let info = factory.info(&instruction);
        let (mut vector, mut reads, mut writes) = (0, 0u64, 0u64);
        for used in info.used_registers() {
            let reg = used.register();
            let bit = if reg.is_gpr() {
                reg.full_register().number()
            } else if reg.is_vector_register() {
                if !matches!(used.access(), OpAccess::Write | OpAccess::CondWrite) {
                    vector = vector.max(8 * reg.size());
                }
                16 + reg.number()
            } else {
                continue;
            };
            if matches!(
                used.access(),
                OpAccess::Read | OpAccess::ReadWrite | OpAccess::ReadCondWrite | OpAccess::CondRead
            ) {
                reads |= 1u64 << bit;
            }
            if matches!(
                used.access(),
                OpAccess::Write | OpAccess::ReadWrite | OpAccess::ReadCondWrite | OpAccess::CondWrite
            ) {
                writes |= 1u64 << bit;
            }
        }
        let access: usize = info.used_memory().iter().map(|op| op.memory_size().size()).sum();
        text.clear();
        formatter.format(&instruction, &mut text);
        rows.row(
            &[
                u64::from(frame),
                instruction.len() as u64,
                vector as u64,
                reads,
                writes,
                access as u64,
                u64::from(instruction.flow_control() == FlowControl::Next),
            ],
            &[&text],
        );
    }
    rows
}
