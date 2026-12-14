use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use pengvin_shader::gfx10::Encoding;
use pengvin_shader::gfx10::exec::Program;
use pengvin_shader::harness::corpus::stages;
use pengvin_shader::spirv::program_id;

type Rows = BTreeMap<String, (u64, BTreeSet<u32>)>;

fn soffset(code: u32) -> String {
    match code {
        0x7D => "null".into(),
        0x80 => "0".into(),
        0..=105 => "sgpr".into(),
        0x81..=0xC0 => format!("{}", code - 0x80),
        _ => format!("code {code:#x}"),
    }
}

fn count(rows: &mut Rows, key: String, id: u32) {
    let row = rows.entry(key).or_default();
    row.0 += 1;
    row.1.insert(id);
}

fn print(rows: &Rows) {
    let mut rows: Vec<_> = rows.iter().collect();
    rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
    for (key, (uses, programs)) in rows {
        println!("{uses}\t{}\t{key}", programs.len());
    }
}

fn main() {
    let Some(dump) = std::env::args().nth(1).map(PathBuf::from) else {
        eprintln!(
            "usage: buffer_census DUMP\n  every MUBUF/MTBUF instruction by addressing and soffset, then those whose V# word 1 or 3 an s_mov earlier in the program set (program order, branches ignored)"
        );
        std::process::exit(2);
    };
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&dump)
        .unwrap_or_else(|e| {
            eprintln!("{}: {e}", dump.display());
            std::process::exit(2);
        })
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    let mut seen = BTreeSet::new();
    let (mut shapes, mut literals) = (Rows::new(), Rows::new());
    let mut sgpr = (0u64, BTreeSet::new());
    let (mut programs, mut with_buffer) = (0u64, 0u64);
    for dir in &dirs {
        for stage in stages(dir) {
            let id = program_id(&stage.code);
            if !seen.insert(id) {
                continue;
            }
            let Ok(program) = Program::new(&stage.code, stage.options.wave64) else {
                continue;
            };
            programs += 1;
            let mut known: HashMap<u32, u32> = HashMap::new();
            let mut any = false;
            for inst in &program.insts {
                let name = inst.name().unwrap_or("?");
                let w0 = inst.words[0];
                match inst.encoding {
                    Encoding::Sop1 | Encoding::Sopk => {
                        let sdst = w0 >> 16 & 0x7F;
                        let ssrc = w0 & 0xFF;
                        let value = match name {
                            "s_mov_b32" if ssrc == 0xFF => inst.words.get(1).copied(),
                            "s_mov_b32" if (0x80..=0xC0).contains(&ssrc) => Some(ssrc - 0x80),
                            "s_movk_i32" => Some(w0 & 0xFFFF),
                            _ => None,
                        };
                        match value {
                            Some(v) => known.insert(sdst, v),
                            None => known.remove(&sdst),
                        };
                        continue;
                    }
                    Encoding::Sop2 | Encoding::Smem => {
                        let sdst = if inst.encoding == Encoding::Smem {
                            w0 >> 6 & 0x7F
                        } else {
                            w0 >> 16 & 0x7F
                        };
                        for r in sdst..sdst + 16 {
                            known.remove(&r);
                        }
                        continue;
                    }
                    Encoding::Mubuf | Encoding::Mtbuf => {}
                    _ => continue,
                }
                any = true;
                let w1 = inst.words[1];
                let idxen = w0 >> 13 & 1;
                let offen = w0 >> 12 & 1;
                let soff = soffset(w1 >> 24);
                let kind = if name.contains("atomic") {
                    "atomic"
                } else if name.contains("store") {
                    "store"
                } else if name.ends_with("_inv") || name.ends_with("_wb") {
                    "cache"
                } else {
                    "load"
                };
                let typed = if inst.encoding == Encoding::Mtbuf || name.contains("_format_") {
                    " typed"
                } else {
                    ""
                };
                let inst_offset = if w0 & 0xFFF == 0 { "0" } else { "nonzero" };
                count(
                    &mut shapes,
                    format!(
                        "{kind}{typed} idxen={idxen} offen={offen} inst_offset={inst_offset} soffset={soff}"
                    ),
                    id,
                );
                if soff == "sgpr" {
                    sgpr.0 += 1;
                    sgpr.1.insert(id);
                }
                let rsrc = (w1 >> 16 & 0x1F) * 4;
                let (word1, word3) = (
                    known.get(&(rsrc + 1)).copied(),
                    known.get(&(rsrc + 3)).copied(),
                );
                if word1.is_none() && word3.is_none() {
                    continue;
                }
                let bits = |w: Option<u32>, shift: u32, mask: u32| {
                    w.map_or("?".into(), |v| (v >> shift & mask).to_string())
                };
                let hex = |w: Option<u32>| w.map_or("run time".into(), |v| format!("{v:#x}"));
                count(
                    &mut literals,
                    format!(
                        "word1={} word3={} swizzle={} add_tid={} oob_select={} idxen={idxen} soffset={soff}",
                        hex(word1),
                        hex(word3),
                        bits(word1, 31, 1),
                        bits(word3, 23, 1),
                        bits(word3, 28, 3)
                    ),
                    id,
                );
            }
            with_buffer += u64::from(any);
        }
    }
    println!(
        "{programs} programs, {with_buffer} with a buffer instruction; soffset an SGPR: {} uses in {} programs",
        sgpr.0,
        sgpr.1.len()
    );
    println!("uses\tprograms\taccess");
    print(&shapes);
    println!("uses\tprograms\tV# word 1 or 3 from a literal earlier in the program");
    print(&literals);
}
