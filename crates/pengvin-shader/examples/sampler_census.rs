use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use pengvin_shader::gfx10::exec::Program;
use pengvin_shader::gfx10::samplers::{SamplerBits, SamplerSource, sampler_uses};
use pengvin_shader::harness::corpus::stages;
use pengvin_shader::spirv::program_id;

type Rows = BTreeMap<String, (u64, BTreeSet<u32>)>;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (dump, filter) = match args.as_slice() {
        [dump] => (PathBuf::from(dump), None),
        [dump, flag, text] if flag == "--where" => (PathBuf::from(dump), Some(text.clone())),
        _ => {
            eprintln!(
                "usage: sampler_census DUMP [--where TEXT]\n  every image_sample/image_gather4/image_get_lod by where its S# comes from: four words the program sets (with their filter and TRUNC_COORD), words loaded from memory through the start SGPRs, so many loads deep, or why neither can be followed\n  --where TEXT: also prints the PSO, stage and offset of each use whose row contains TEXT, to stderr"
            );
            std::process::exit(2);
        }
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
    let mut rows = Rows::new();
    let (mut programs, mut sampling, mut gathering) = (0u64, 0u64, 0u64);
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
            let uses = sampler_uses(&program);
            sampling += u64::from(!uses.is_empty());
            gathering += u64::from(uses.iter().any(|u| u.gather));
            for u in uses {
                let op = if u.gather { "gather" } else { "sample" };
                let what = match &u.source {
                    SamplerSource::Literal(words) => {
                        let b = SamplerBits::of(*words);
                        format!("program literal mag={} min={} mip={} trunc_coord={}", b.mag, b.min, b.mip, u8::from(b.trunc_coord))
                    }
                    SamplerSource::Loaded(_) => format!("loaded, {} deep (run time)", u.source.depth()),
                    SamplerSource::Other(why) => format!("not followed: {why}"),
                };
                let key = format!("{op}\t{} {what}", stage.label);
                if filter.as_ref().is_some_and(|text| key.contains(text.as_str())) {
                    eprintln!("{}\t{}\t{:#x}\t{key}", dir.display(), stage.label, u.at);
                }
                let row = rows.entry(key).or_default();
                row.0 += 1;
                row.1.insert(id);
            }
        }
    }
    println!("{programs} programs, {sampling} with a sampling instruction, {gathering} with a gather");
    println!("uses\tprograms\top\tstage and S# source");
    let mut rows: Vec<_> = rows.iter().collect();
    rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
    for (key, (uses, ids)) in rows {
        println!("{uses}\t{}\t{key}", ids.len());
    }
}
