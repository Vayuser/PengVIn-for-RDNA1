use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use pengvin_shader::gfx10::{self, Encoding, Fields, Instruction, Operand};
use pengvin_shader::harness::corpus;

const USAGE: &str = "scc_live [DUMP_DIR] [NAME,NAME...]: for every use of the named instructions
(default s_lshl1_add_u32..s_lshl4_add_u32) in a PSO dump (default /mnt/Games/pengvin-data/pso-dump),
follows every path of the program as gfx10::decode decodes it (both sides of a conditional branch, a
call's target and its return) until SCC is written again, and counts the use as live (an instruction
reads SCC first: listed with the reader), unknown (a path reaches an indirect jump or the end of the
code first) or dead. Readers: s_cbranch_scc*, s_cselect_*, s_cmov*, s_addc_u32, s_subb_u32, SCC as a
source operand of any scalar or vector instruction, s_getreg_b32 of HW_REG_STATUS. Writers: SOPC
compares, s_cmpk_*, s_addk_i32, SOP2 but s_cselect/s_bfm/s_mul_i32/s_mul_hi/s_pack, and the SOP1
instructions that set SCC.";

#[derive(Clone, Copy)]
enum Next {
    To(usize),
    Unknown(&'static str),
}

fn after(list: &[Instruction], at: &HashMap<usize, usize>, i: usize) -> Vec<Next> {
    let inst = &list[i];
    let end = inst.offset + 4 * inst.words.len();
    let next = || at.get(&end).map_or(Next::Unknown("the end of the code"), |&j| Next::To(j));
    let target = || {
        let t = end as i64 + 4 * i64::from(inst.words[0] as u16 as i16);
        usize::try_from(t)
            .ok()
            .and_then(|t| at.get(&t))
            .map_or(Next::Unknown("a branch outside the decoded code"), |&j| Next::To(j))
    };
    match (inst.encoding, inst.name().unwrap_or("")) {
        (Encoding::Sopp, "s_endpgm" | "s_endpgm_saved" | "s_endpgm_ordered_ps_done" | "s_code_end") => vec![],
        (Encoding::Sopp, "s_branch") => vec![target()],
        (Encoding::Sopp, name) if name.starts_with("s_cbranch_") => vec![target(), next()],
        (Encoding::Sopk, "s_call_b64") => vec![target(), next()],
        (Encoding::Sop1, "s_setpc_b64" | "s_swappc_b64" | "s_rfe_b64") => vec![Next::Unknown("an indirect jump")],
        _ => vec![next()],
    }
}

fn reads_scc(inst: &Instruction) -> bool {
    let name = inst.name().unwrap_or("");
    let by_name = name.starts_with("s_cbranch_scc")
        || name.starts_with("s_cselect")
        || name.starts_with("s_cmov")
        || name == "s_addc_u32"
        || name == "s_subb_u32"
        || (name == "s_getreg_b32" && inst.words[0] & 0x3f == 2);
    let scc = |o: &Operand| matches!(o, Operand::Const(253));
    by_name
        || match inst.fields(true) {
            Fields::Sop { src, .. } => src.iter().any(scc),
            Fields::Valu(v) => v.src.iter().any(scc),
            _ => false,
        }
}

fn writes_scc(inst: &Instruction) -> bool {
    let name = inst.name().unwrap_or("");
    match inst.encoding {
        Encoding::Sop2 => !(name.starts_with("s_cselect")
            || name.starts_with("s_bfm")
            || name == "s_mul_i32"
            || name.starts_with("s_mul_hi")
            || name.starts_with("s_pack")),
        Encoding::Sop1 => {
            name.starts_with("s_not")
                || name.starts_with("s_wqm")
                || name.starts_with("s_bcnt")
                || name.starts_with("s_quadmask")
                || name == "s_abs_i32"
                || name.contains("saveexec")
                || name.contains("wrexec")
        }
        Encoding::Sopc => name.starts_with("s_cmp") || name.starts_with("s_bitcmp"),
        Encoding::Sopk => name.starts_with("s_cmpk") || name == "s_addk_i32",
        _ => false,
    }
}

enum Verdict {
    Dead,
    Live(&'static str, usize),
    Unknown(&'static str),
}

fn verdict(list: &[Instruction], at: &HashMap<usize, usize>, from: usize) -> Verdict {
    let mut seen = vec![false; list.len()];
    let mut stack = after(list, at, from);
    let mut unknown = None;
    while let Some(next) = stack.pop() {
        let j = match next {
            Next::To(j) => j,
            Next::Unknown(why) => {
                unknown.get_or_insert(why);
                continue;
            }
        };
        if std::mem::replace(&mut seen[j], true) {
            continue;
        }
        let inst = &list[j];
        if reads_scc(inst) {
            return Verdict::Live(inst.name().unwrap_or("?"), inst.offset);
        }
        if !writes_scc(inst) {
            stack.extend(after(list, at, j));
        }
    }
    unknown.map_or(Verdict::Dead, Verdict::Unknown)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().skip(1).any(|a| a == "-h" || a == "--help") || args.len() > 3 {
        println!("{USAGE}");
        return;
    }
    let dir = PathBuf::from(args.get(1).map_or("/mnt/Games/pengvin-data/pso-dump", String::as_str));
    let names: Vec<String> = args.get(2).map_or_else(
        || (1..=4).map(|n| format!("s_lshl{n}_add_u32")).collect(),
        |list| list.split(',').map(str::to_owned).collect(),
    );
    let mut psos: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .collect();
    psos.sort();
    let (mut stages, mut failed, mut with_use, mut uses, mut dead) = (0, 0, 0, 0, 0);
    let mut programs = std::collections::BTreeSet::new();
    let mut by_stage: BTreeMap<String, usize> = BTreeMap::new();
    let mut live = Vec::new();
    let mut unknown: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for pso in &psos {
        for stage in corpus::stages(pso) {
            stages += 1;
            let Ok(list) = gfx10::decode(&stage.code) else {
                failed += 1;
                continue;
            };
            let at: HashMap<usize, usize> = list.iter().enumerate().map(|(i, x)| (x.offset, i)).collect();
            let id = pengvin_shader::spirv::program_id(&stage.code);
            let mut any = false;
            for (i, inst) in list.iter().enumerate() {
                let Some(name) = inst.name().filter(|n| names.iter().any(|w| w == n)) else {
                    continue;
                };
                any = true;
                uses += 1;
                *by_stage.entry(format!("{} {name}", stage.label)).or_default() += 1;
                let site = format!("{id:08x} {}/{} {name}@{:#x}", stage.pso, stage.label, inst.offset);
                match verdict(&list, &at, i) {
                    Verdict::Dead => dead += 1,
                    Verdict::Live(reader, offset) => live.push(format!("{site} read by {reader}@{offset:#x}")),
                    Verdict::Unknown(why) => unknown.entry(why).or_default().push(site),
                }
            }
            if any {
                with_use += 1;
                programs.insert(id);
            }
        }
    }
    println!("{stages} stages, {failed} not decoded; {with_use} stages ({} programs) use {}", programs.len(), names.join(","));
    println!("{uses} uses: dead {dead}, live {}, unknown {}", live.len(), unknown.values().map(Vec::len).sum::<usize>());
    for (k, n) in &by_stage {
        println!("  {k}: {n}");
    }
    for l in &live {
        println!("live {l}");
    }
    for (why, sites) in &unknown {
        println!("unknown, {why}: {}", sites.len());
        for s in sites.iter().take(20) {
            println!("  {s}");
        }
    }
}
