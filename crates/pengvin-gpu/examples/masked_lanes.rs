use std::path::Path;

use pengvin_shader::harness::asm::{Arg, Mods, assemble, program};

const EXEC_LO: u8 = 126;
const EXEC_HI: u8 = 127;
const MINUS_ONE: u16 = 193;
const MASKS: [(u32, u32); 4] = [(0x0000_ffff, 0xffff_0000), (0xaaaa_aaaa, 0x5555_5555), (0x00ff_00f0, 0x0f00_ff00), (0x8000_0001, 0x0000_0000)];
const TABLES: [(u32, u32); 2] = [(0x7654_3210, 0xfedc_ba98), (0x4b5a_6978, 0x0f1e_2d3c)];
const SWIZZLES: [u16; 4] = [0x801b, 0x80b1, 0x7c1f, 0x041f];

fn asm(name: &str, dst: Arg, src: &[Arg], opsel: u8) -> Vec<u32> {
    assemble(name, Some(dst), src, Mods { opsel, ..Mods::default() }).unwrap_or_else(|| panic!("{name} does not assemble"))
}

fn write(dir: &Path, name: &str, wave64: bool, mask: (u32, u32), setup: &[Vec<u32>], read: Vec<u32>) {
    let mut insts: Vec<Vec<u32>> = setup.to_vec();
    insts.push(asm("s_mov_b32", Arg::S(EXEC_LO), &[Arg::Lit(mask.0)], 0));
    if wave64 {
        insts.push(asm("s_mov_b32", Arg::S(EXEC_HI), &[Arg::Lit(mask.1)], 0));
    }
    insts.push(read);
    insts.push(asm("s_mov_b32", Arg::S(EXEC_LO), &[Arg::Code(MINUS_ONE)], 0));
    if wave64 {
        insts.push(asm("s_mov_b32", Arg::S(EXEC_HI), &[Arg::Code(MINUS_ONE)], 0));
    }
    let code = program(&insts);
    let mut packet = [0u8; 0x1c];
    packet[0x0c..0x0e].copy_from_slice(&64u16.to_le_bytes());
    packet[0x0e..0x10].copy_from_slice(&1u16.to_le_bytes());
    packet[0x10..0x12].copy_from_slice(&1u16.to_le_bytes());
    packet[0x12..0x14].copy_from_slice(&(if wave64 { 0u16 } else { 0x10 }).to_le_bytes());
    packet[0x14..0x18].copy_from_slice(&(1u32 | u32::from(pengvin_shader::native::FLOAT_MODE) << 12).to_le_bytes());
    let stage = dir.join(format!("218_{name}_{}_{:08x}", if wave64 { "w64" } else { "w32" }, mask.0));
    std::fs::create_dir_all(&stage).expect("stage folder");
    std::fs::write(stage.join("w1_1c.bin"), packet).expect("packet");
    std::fs::write(stage.join(format!("w5_{:x}.bin", code.len())), code).expect("code");
    std::fs::write(stage.join("w7_c.bin"), [0u8; 12]).expect("metadata");
}

fn main() {
    let dir = std::env::args().nth(1).expect("masked_lanes DIR");
    let dir = Path::new(&dir);
    let mut count = 0;
    for wave64 in [false, true] {
        for mask in MASKS {
            for (t, table) in TABLES.iter().enumerate() {
                let tables = [asm("s_mov_b32", Arg::S(4), &[Arg::Lit(table.0)], 0), asm("s_mov_b32", Arg::S(5), &[Arg::Lit(table.1)], 0)];
                for name in ["v_permlane16_b32", "v_permlanex16_b32"] {
                    for (form, opsel) in [("none", 0), ("fi", 1), ("bound", 2)] {
                        let read = asm(name, Arg::V(2), &[Arg::V(1), Arg::S(4), Arg::S(5)], opsel);
                        let short = if name.contains('x') { "x16" } else { "p16" };
                        write(dir, &format!("{short}_{form}_t{t}"), wave64, mask, &tables, read);
                        count += 1;
                    }
                }
            }
            for pattern in SWIZZLES {
                let mut read = asm("ds_swizzle_b32", Arg::V(2), &[Arg::V(1)], 0);
                read[0] |= u32::from(pattern);
                write(dir, &format!("swizzle_{pattern:04x}"), wave64, mask, &[], read);
                count += 1;
            }
            write(dir, "bpermute", wave64, mask, &[], asm("ds_bpermute_b32", Arg::V(2), &[Arg::V(0), Arg::V(1)], 0));
            count += 1;
            for offset in [4u16, 0x7c, 0x84, 0xfffc] {
                let mut read = asm("ds_bpermute_b32", Arg::V(2), &[Arg::V(0), Arg::V(1)], 0);
                read[0] |= u32::from(offset);
                write(dir, &format!("bpermute_o{offset:04x}"), wave64, mask, &[], read);
                count += 1;
            }
            for offset in [0u16, 0x84] {
                let mut read = asm("ds_permute_b32", Arg::V(2), &[Arg::V(0), Arg::V(1)], 0);
                read[0] |= u32::from(offset);
                write(dir, &format!("permute_o{offset:04x}"), wave64, mask, &[], read);
                count += 1;
            }
        }
    }
    println!("{count} programs in {}", dir.display());
}
