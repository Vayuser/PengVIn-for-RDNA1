use std::collections::BTreeMap;
use std::path::PathBuf;
use pengvin_shader::gfx10;
use pengvin_shader::native;
use pengvin_shader::{Container, FourCC};

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .expect("usage: cargo run -p pengvin-shader --example containers -- FILE"),
    );
    let bytes = std::fs::read(&path)?;
    let mut found = 0usize;
    let mut accepted = 0usize;
    let mut refused = 0usize;
    let mut refusals = BTreeMap::<String, usize>::new();
    let mut unknown = BTreeMap::<(String, u16), usize>::new();
    let mut at = 0usize;
    while let Some(relative) = bytes[at..].windows(4).position(|window| window == b"DXBC") {
        at += relative;
        let Some(total) = u32_at(&bytes, at + 0x18).map(|n| n as usize) else {
            at += 4;
            continue;
        };
        let Some(end) = at
            .checked_add(total)
            .filter(|&end| total >= 0x20 && end <= bytes.len())
        else {
            at += 4;
            continue;
        };
        let Ok(container) = Container::parse(&bytes[at..end]) else {
            at += 4;
            continue;
        };
        found += 1;
        let tags = container
            .parts
            .iter()
            .map(|part| part.fourcc.to_string())
            .collect::<Vec<_>>();
        println!("container {found} @ {at:#x}: {}", tags.join(" "));
        if let Some(part) = pengvin_shader::selected_native_part(&container) {
            let programs = if part.fourcc == FourCC(*b"FSPX") {
                native::fspx_program(part.data).map(|p| vec![p])
            } else {
                pengvin_shader::native_programs(part.data)
            };
            if let Ok(programs) = programs {
                accepted += 1;
                for program in programs {
                    if let Ok(instructions) = gfx10::decode(&program.code) {
                        for instruction in instructions
                            .into_iter()
                            .filter(|instruction| instruction.name().is_none())
                        {
                            *unknown
                                .entry((format!("{:?}", instruction.encoding), instruction.opcode))
                                .or_default() += 1;
                        }
                    }
                }
                at = end;
                continue;
            }
        }
        refused += 1;
        *refusals.entry(tags.join(" ")).or_default() += 1;
        at = end;
    }
    println!("containers found: {found}; accepted: {accepted}; refused: {refused}");
    println!("refused by tags: {refusals:?}");
    println!("unknown opcodes by (encoding, opcode): {unknown:?}");
    Ok(())
}
