use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use pengvin_shader::gfx10::exec::Program;
use pengvin_shader::harness::corpus::{Stage, render_state, stages, used_resources};
use pengvin_shader::harness::writers;
use pengvin_shader::spirv::program_id;

const USAGE: &str = "shader ID|PSO_DIR|CODE_FILE|census|wholewave|barriers|partial|regions|depth|rounding|listing DIR [--dump DIR] [--pipelines] [--stage cs|ps|vs|prim] [--at OFFSET [--around N]] [--writers REG]... [--uses NAME]
  ID          the eight hex digits the log, stores.txt and recent.txt give a program
  census      every instruction of the dump by name and form (VALU modifiers, tfe and lwe of image and buffer
              instructions), with how many programs use it
  wholewave   every program that turns every lane on (s_or_saveexec sN, -1) and reads other lanes (DPP,
              permlane, readlane, swizzle, permute) before it puts EXEC back: lanes off on the host are not
              written there, so such a read can take another wave's leftovers
  barriers    every program whose waves can pass a different number of s_barrier before one of them
              or before the end, on some paths: the console pairs barriers by arrival, Vulkan by instance
  partial     every compute, vertex or mesh program whose group leaves its last wave partly empty, with the
              instructions in it that read other lanes (DPP, permlane, readlane, swizzle, permute)
  regions     every divergent region the translation forms (lanes run under EXEC as a branch) in which
              an instruction reads an SGPR an earlier one of the region wrote, by writer and reader
  depth       every pixel program by what its DB_SHADER_CONTROL says of a pixel the depth test hides
              (native::DepthClass), with Z_ORDER, KILL_ENABLE, Z_EXPORT_ENABLE and whether it stores to or
              does atomics on memory; then each class by whether its pipelines write depth or stencil
                declared  DEPTH_BEFORE_SHADER: the test comes first, the program never runs for that pixel
                early     Z_ORDER early, no kill and no export: the same, without saying so
                late      exports depth or stencil, or Z_ORDER late or re-Z: the program runs before the test
                kill      KILL_ENABLE, no export: an early test is exact where the pipeline writes neither
                          depth nor stencil
                mask      MASK_EXPORT_ENABLE or COVERAGE_TO_MASK_ENABLE
              depth and stencil writes are the pipeline header's DB_DEPTH_CONTROL, DB_STENCIL_CONTROL and
              DB_STENCILREFMASK read by AMD's public layouts, which no run of ours has proven
  tsharp      every instruction that reads a word of a T# other than as an image instruction's resource (a
              scalar bit extract of its size or levels, say), by word, bits and the console's field there,
              followed along branches, s_mov copies and lane spills: those bits are the T# the title holds
  --pipelines with depth: one line a pipeline instead, with its pixel program, class and writes
  rayquery    every BVH intersect instruction (the console's lowering of an inline RayQuery) by program:
              the smallest loop around it, the node pointer and ray registers, the LDS stack pushes
              and pops, instance-descriptor loads and the 0xfffe turn cap in the loop, and the
              places outside it the loop branches to; then the walks counted by form
  rounding    every program by its header's FLOAT_MODE, whether it writes MODE (s_round_mode, s_setreg)
              and how its half and double results round, MODE's field being followed through the
              program's constant writes: all to nearest, all toward zero, or both; then the
              instructions the translation rounds to nearest where MODE does not hold that
  listing     our reading of each program under DIR beside the console compiler's own listing
              (a cook leaves both): where the two texts differ
  --uses      with census: the programs that use the instruction NAME, and where in each
  --tested DIR [--case NAME]...   with census: forms in the title dump absent from the cooked tests in DIR
  --dump      the PSO dump searched for ID (default local/pso-dump)
  --at        only the instructions around that byte offset (default 24 before, 8 after)
  --writers   what last wrote REG (s4, v12, exec, scc) before --at, in straight-line code
  --spirv     write our translation of the program to FILE, for a GFX12 host (FILE.N for a second stage)
  --plain     with --spirv: without RADV's own instructions, for spirv-val
  --counted   with --spirv: as a compute program the title dispatches by thread count
  --full-buffers  with --spirv: translate every buffer access in full, off the card's native buffer instructions
  --quad-mask         with --spirv: a pixel program as translated for a host without the card's per-pixel sample mask (it reads QUAD_HIDDEN)
  --ray-nodes native|lowered|structures  with --spirv: how the program walks the BVH (default native); a run where the host's
              structures do not stand in (no host ray tracing) walks the console's nodes,
              native where RADV.bvh64 is there and lowered where it is not";

fn fail(text: &str) -> ! {
    eprintln!("{text}");
    std::process::exit(2);
}

fn hex(text: &str) -> Option<usize> {
    usize::from_str_radix(text.trim_start_matches("0x"), 16).ok()
}

fn index(dump: &Path) -> Vec<(u32, String, String)> {
    let cached = dump.join("ids.tsv");
    let count = std::fs::read_dir(dump).map(|d| d.count()).unwrap_or(0);
    if let Ok(text) = std::fs::read_to_string(&cached) {
        let mut lines = text.lines();
        if lines.next() == Some(&format!("{count}")) {
            return lines
                .filter_map(|l| {
                    let mut f = l.split('\t');
                    Some((u32::from_str_radix(f.next()?, 16).ok()?, f.next()?.to_owned(), f.next()?.to_owned()))
                })
                .collect();
        }
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dump).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut found = Vec::new();
    for dir in &dirs {
        for stage in stages(dir) {
            found.push((program_id(&stage.code), stage.label.to_owned(), stage.pso));
        }
    }
    let mut text = format!("{}\n", count + usize::from(!cached.exists()));
    for (id, label, pso) in &found {
        text.push_str(&format!("{id:08x}\t{label}\t{pso}\n"));
    }
    let _ = std::fs::write(&cached, text);
    found
}

fn wholewave(dump: &Path) {
    use std::collections::BTreeMap;
    use pengvin_shader::gfx10::Fields;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dump).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut seen = BTreeSet::new();
    let mut by_stage: BTreeMap<&str, [u64; 6]> = BTreeMap::new();
    let mut unknown_by_first: BTreeMap<String, u64> = BTreeMap::new();
    for dir in &dirs {
        for stage in stages(dir) {
            if !seen.insert(program_id(&stage.code)) {
                continue;
            }
            let Ok(program) = Program::new(&stage.code, stage.options.wave64) else {
                continue;
            };
            let known = pengvin_shader::spirv::whole_wave_reductions(&stage.code, stage.options.wave64).unwrap_or_default();
            let (mut all_on, mut regions, mut reads, mut first) = (false, 0u64, 0u64, None);
            let (mut start, mut reading, mut other) = (0usize, None::<String>, 0u64);
            let mut close = |start: usize, end: usize, reading: &Option<String>, other: &mut u64| {
                if let Some(form) = reading
                    && !known.iter().any(|&k| k > start && k < end)
                {
                    *other += 1;
                    *unknown_by_first.entry(form.clone()).or_default() += 1;
                }
            };
            for (inst, fields) in program.insts.iter().zip(&program.fields) {
                let name = inst.name().unwrap_or("");
                let text = inst.text(stage.options.wave64);
                if name.starts_with("s_or_saveexec") && text.ends_with(", -1") {
                    if all_on {
                        close(start, inst.offset, &reading, &mut other);
                    }
                    all_on = true;
                    regions += 1;
                    (start, reading) = (inst.offset, None);
                } else if all_on && name.starts_with("s_mov_b") && (text.contains(" exec_lo,") || text.contains(" exec,")) {
                    all_on = false;
                    close(start, inst.offset, &reading, &mut other);
                } else if all_on
                    && (matches!(fields, Fields::Valu(v) if v.dpp.is_some())
                        || name.contains("permlane")
                        || name.contains("readlane")
                        || name.starts_with("ds_swizzle")
                        || name.starts_with("ds_bpermute")
                        || name.starts_with("ds_permute"))
                {
                    reads += 1;
                    reading.get_or_insert_with(|| format!("{} {}", stage.label, name));
                    first.get_or_insert(inst.offset);
                }
            }
            if all_on {
                close(start, usize::MAX, &reading, &mut other);
            }
            let row = by_stage.entry(stage.label).or_default();
            row[0] += 1;
            if reads > 0 {
                row[1] += 1;
                row[2] += regions;
                row[3] += reads;
                row[4] += u64::from(other > 0);
                row[5] += other;
                println!(
                    "{:08x} {} of {}: {regions} all-lanes regions, {reads} reads of other lanes in them, the first at {:#x}; {other} not a reduction the lowering knows",
                    program_id(&stage.code),
                    stage.label,
                    stage.pso,
                    first.unwrap_or(0)
                );
            }
        }
    }
    for (label, [programs, with, regions, reads, unknown, unknown_regions]) in by_stage {
        println!(
            "{label}: {with} of {programs} programs read other lanes with every lane on ({regions} regions, {reads} reads); \
             {unknown} of them ({unknown_regions} regions) in a way the lowering does not replace"
        );
    }
    for (form, regions) in unknown_by_first {
        println!("not replaced, by the region's first read of other lanes: {regions} regions start with {form}");
    }
}

type Forms = BTreeMap<String, (u64, u64)>;

fn census_forms(dump: &Path, uses: Option<&str>, cases: &[String]) -> (usize, Forms) {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dump).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut seen = BTreeSet::new();
    let mut forms = Forms::new();
    for dir in &dirs {
        if !cases.is_empty() && dir.file_name().and_then(|s| s.to_str()).is_none_or(|name| !cases.iter().any(|case| case == name)) {
            continue;
        }
        for stage in stages(dir) {
            if !seen.insert(program_id(&stage.code)) {
                continue;
            }
            let Ok(program) = Program::new(&stage.code, stage.options.wave64).map(|p| p.starting(stage.options.float_mode)) else {
                continue;
            };
            if let Some(name) = uses {
                let at: Vec<usize> = program.insts.iter().filter(|i| i.name() == Some(name)).map(|i| i.offset).collect();
                for inst in program.insts.iter().filter(|i| i.name() == Some(name)) {
                    let text = inst.text(stage.options.wave64);
                    let shape: String = text.split(' ').map(|w| if w.starts_with('v') || w.starts_with("s[") || (w.starts_with('s') && w[1..].trim_end_matches(',').parse::<u32>().is_ok()) { "r" } else { w }).collect::<Vec<_>>().join(" ");
                    forms.entry(shape).or_default().0 += 1;
                }
                if !at.is_empty() {
                    let first: Vec<String> = at.iter().take(6).map(|o| format!("{o:#x}")).collect();
                    println!("{:08x} {} of {}: {} at {}", program_id(&stage.code), stage.label, stage.pso, at.len(), first.join(" "));
                }
                continue;
            }
            let mut here = BTreeSet::new();
            for (inst, fields) in program.insts.iter().zip(&program.fields) {
                let form = pengvin_shader::gfx10::form(inst, fields);
                let count = forms.entry(form.clone()).or_default();
                count.0 += 1;
                if here.insert(form) {
                    count.1 += 1;
                }
            }
        }
    }
    (seen.len(), forms)
}

fn census(dump: &Path, uses: Option<&str>) {
    let (programs, forms) = census_forms(dump, uses, &[]);
    if uses.is_some() {
        let mut shapes: Vec<(String, (u64, u64))> = forms.into_iter().collect();
        shapes.sort_by_key(|r| std::cmp::Reverse(r.1.0));
        for (shape, (count, _)) in shapes.iter().take(24) {
            println!("{count}\t{shape}");
        }
        return;
    }
    let mut rows: Vec<(String, (u64, u64))> = forms.into_iter().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1.0));
    println!("{} programs, {} forms; uses, programs, form", programs, rows.len());
    for (form, (uses, programs)) in rows {
        println!("{uses}\t{programs}\t{form}");
    }
}

fn census_coverage(dump: &Path, tested_dir: &Path, cases: &[String]) {
    if !dump.is_dir() || !tested_dir.is_dir() {
        fail("coverage needs a shader dump and a cooked test directory");
    }
    let (programs, title) = census_forms(dump, None, &[]);
    let (tested_programs, tested) = census_forms(tested_dir, None, cases);
    if title.is_empty() || tested.is_empty() {
        fail("no shader instructions found in the dump or selected cooked tests");
    }
    let total = title.len();
    let mut missing: Vec<_> = title.into_iter().filter(|(form, _)| !tested.contains_key(form)).collect();
    missing.sort_by(|a, b| b.1.1.cmp(&a.1.1).then_with(|| b.1.0.cmp(&a.1.0)));
    println!(
        "Instruction coverage: {}/{} title forms, {} missing ({} cooked programs against {} title programs)",
        total - missing.len(), total, missing.len(), tested_programs, programs,
    );
    println!("uses\tprograms\tmissing form");
    for (form, (uses, programs)) in missing {
        println!("{uses}\t{programs}\t{form}");
    }
}

fn container_stages(code: &[u8], what: &str) -> Vec<Stage> {
    use pengvin_shader::native::{HwStage, StageIo};
    let container = pengvin_shader::Container::parse(code).unwrap_or_else(|e| fail(&format!("{what}: {e}")));
    let Some(part) = [*b"DXIL", *b"FSPX"].into_iter().find_map(|tag| container.part(pengvin_shader::FourCC(tag))) else {
        return Vec::new();
    };
    let programs = pengvin_shader::native_programs(part.data).unwrap_or_else(|e| fail(&format!("{what}: {e}")));
    programs
        .into_iter()
        .map(|p| {
            let mut options = pengvin_shader::ShaderOptions { wave64: p.wave64, vgprs: p.vgprs, float_mode: p.float_mode, ..Default::default() };
            if let StageIo::Cs(cs) = &p.io {
                options.stage = pengvin_shader::ShaderStage::Compute;
                options.workgroup_size = cs.threads.map(|t| t.max(1));
                options.lds_bytes = cs.lds_bytes();
                options.user_sgpr_count = cs.user_sgprs().min(32);
                options.compute_rsrc2 = cs.rsrc2;
            }
            if let StageIo::Ms(ms) = &p.io {
                options.stage = pengvin_shader::ShaderStage::Mesh;
                options.workgroup_size = [ms.threads, 1, 1];
                options.lds_bytes = ms.lds_bytes;
                options.mesh_max_vertices = ms.max_vertices;
                options.mesh_max_primitives = ms.max_primitives;
                options.ngg_es_verts = ms.threads;
                options.vs_clip_cntl = ms.clip_cntl;
                options.mesh_topology = if ms.topology == 1 { pengvin_shader::spirv::MeshTopology::Lines } else { pengvin_shader::spirv::MeshTopology::Triangles };
            }
            let label = match p.stage {
                HwStage::Ms => "ms",
                HwStage::Ps => "container ps",
                HwStage::Vs => "container vs",
                HwStage::Cs => "container cs",
                HwStage::As => "as",
                _ => "container",
            };
            Stage { pso: what.to_owned(), label, code: p.patched_code(), options }
        })
        .collect()
}

fn barriers(dump: &Path) {
    use std::collections::BTreeMap;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dump).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut seen = BTreeSet::new();
    let mut rows: BTreeMap<&str, [u64; 6]> = BTreeMap::new();
    for dir in &dirs {
        let mut found = stages(dir);
        let mut pieces: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
        pieces.sort();
        for piece in pieces {
            let name = piece.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if dir.file_name().and_then(|n| n.to_str()).is_some_and(|d| d.starts_with("2b0_")) && name.starts_with('w')
                && let Ok(code) = std::fs::read(&piece) && code.starts_with(b"DXBC") {
                    found.extend(container_stages(&code, &piece.display().to_string()));
                }
        }
        for stage in found {
            let id = program_id(&stage.code);
            if !seen.insert(id) {
                continue;
            }
            let Ok((console, ours)) = pengvin_shader::spirv::barrier_shape(&stage.code, stage.options.wave64, stage.options.stage) else {
                continue;
            };
            let row = rows.entry(stage.label).or_default();
            row[0] += 1;
            row[1] += u64::from(console.barriers > 0);
            row[2] += u64::from(!console.even());
            row[3] += u64::from(console.in_loops && console.barriers > 0);
            row[4] += u64::from(!ours.even());
            row[5] += u64::from(ours.barriers != console.barriers);
            if !console.even() && stage.label == "cs" {
                let splits = pengvin_shader::spirv::compute_group_splits(&stage.code, stage.options.wave64, stage.options.compute_rsrc2).unwrap_or_default();
                let at: Vec<String> = splits.iter().map(|(at, cond)| format!("{at:#x} {cond}")).collect();
                println!(
                    "{id:08x} cs: branches whose condition can differ between the group's waves where the barriers ahead differ: {}",
                    if at.is_empty() { "none".to_owned() } else { at.join(", ") }
                );
            }
            if !console.even() {
                let uneven: Vec<String> = console.uneven.iter().map(|(at, counts)| format!("{at:#x} after {counts:?}")).collect();
                println!(
                    "{id:08x} {} of {}: {} barriers, reached at {}; ends after {:?}; translated, {} barriers{}",
                    stage.label,
                    stage.pso,
                    console.barriers,
                    if uneven.is_empty() { "one count each".to_owned() } else { uneven.join(", ") },
                    console.ends,
                    ours.barriers,
                    if ours.even() { ", every path passes the same ones" } else { ", still uneven" }
                );
            }
        }
    }
    println!("stage\tprograms\twith s_barrier\tuneven on the console\ta barrier in a loop\tuneven translated\tprograms with barriers left out");
    for (label, row) in rows {
        println!("{label}\t{}\t{}\t{}\t{}\t{}\t{}", row[0], row[1], row[2], row[3], row[4], row[5]);
    }
}

fn rayquery(dump: &Path) {
    use std::collections::BTreeMap;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dump).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut seen = BTreeSet::new();
    let mut forms: BTreeMap<String, (u64, BTreeSet<u32>)> = BTreeMap::new();
    let mut getter_forms: BTreeMap<String, (u64, BTreeSet<u32>)> = BTreeMap::new();
    for dir in &dirs {
        for stage in stages(dir) {
            let id = program_id(&stage.code);
            if !seen.insert(id) {
                continue;
            }
            let Ok(walks) = pengvin_shader::spirv::rayquery_walks(&stage.code, stage.options.wave64) else {
                continue;
            };
            if walks.is_empty() {
                continue;
            }
            println!("{id:08x} {} of {}: {} intersects, wave{}", stage.label, stage.pso, walks.len(), if stage.options.wave64 { 64 } else { 32 });
            for w in &walks {
                let ray = w.ray().map_or_else(
                    || format!("address {:?}", w.addr),
                    |r| format!("node v{:?} extent v{} origin v{:?} dir v{:?} inv v{:?}", r.node, r.extent, r.origin, r.dir, r.inv_dir),
                );
                let span = w.span.map_or_else(|| "no loop".to_owned(), |(a, b)| format!("loop {a:#06x}..{b:#06x}"));
                let exits: Vec<String> = w.exits.iter().map(|e| format!("{e:#06x}")).collect();
                println!(
                    "  {:#06x} {} -> v{}: {span}, {ray}; pushes {} pops {} instance loads {}{}; exits {}",
                    w.at,
                    if w.bvh64 { "bvh64" } else { "bvh" },
                    w.result,
                    w.pushes,
                    w.pops,
                    w.instance_loads,
                    if w.capped { ", capped" } else { "" },
                    if exits.is_empty() { "none".to_owned() } else { exits.join(" ") }
                );
                let getters: Vec<String> = w.getters.iter().map(|g| format!("{:#06x} v{}{:+}", g.at, g.root, g.offset)).collect();
                println!(
                    "    results v{:?}; getters {}",
                    w.results,
                    if getters.is_empty() { "none".to_owned() } else { getters.join(", ") }
                );
                let mut offsets: Vec<i64> = w.getters.iter().map(|g| g.offset).collect();
                offsets.sort_unstable();
                offsets.dedup();
                let entry = getter_forms.entry(format!("{offsets:?}")).or_default();
                entry.0 += 1;
                entry.1.insert(id);
                let form = format!(
                    "{}{}, {} exit{}, {}",
                    if w.instance_loads > 0 { "instance step" } else { "one level" },
                    if w.capped { ", capped" } else { "" },
                    w.exits.len(),
                    if w.exits.len() == 1 { "" } else { "s" },
                    if w.span.is_some() { "in a loop" } else { "no loop" }
                );
                let entry = forms.entry(form).or_default();
                entry.0 += 1;
                entry.1.insert(id);
            }
        }
    }
    println!("form\twalks\tprograms");
    for (form, (walks, ids)) in forms {
        println!("{form}\t{walks}\t{}", ids.len());
    }
    println!("getter offsets\twalks\tprograms");
    for (form, (walks, ids)) in getter_forms {
        println!("{form}\t{walks}\t{}", ids.len());
    }
}

fn tsharp(dump: &Path) {
    use std::collections::BTreeMap;
    const FIELDS: [&[(&str, u32, u32)]; 8] = [
        &[("BASE_ADDRESS", 0, 31)],
        &[("BASE_ADDRESS_HI", 0, 7), ("MIN_LOD", 8, 19), ("FORMAT", 20, 28), ("WIDTH_LO", 30, 31)],
        &[("WIDTH_HI", 0, 11), ("HEIGHT", 14, 27), ("RESOURCE_LEVEL", 31, 31)],
        &[("DST_SEL", 0, 11), ("BASE_LEVEL", 12, 15), ("LAST_LEVEL", 16, 19), ("SW_MODE", 20, 24), ("BC_SWIZZLE", 25, 27), ("TYPE", 28, 31)],
        &[("DEPTH", 0, 12), ("PITCH_MSB", 13, 13), ("BASE_ARRAY", 16, 28)],
        &[("ARRAY_PITCH", 0, 3), ("MAX_MIP", 4, 7), ("MIN_LOD_WARN", 8, 19), ("PERF_MOD", 20, 22), ("CORNER_SAMPLES", 23, 23), ("LOD_HDW_CNT_EN", 25, 25), ("PRT_DEFAULT", 26, 26), ("BIG_PAGE", 31, 31)],
        &[("COUNTER_BANK_ID", 0, 7), ("LLC_NOALLOC", 8, 9), ("ITERATE_256", 10, 10), ("BLOCK_SIZES", 15, 18), ("META_FLAGS", 19, 23), ("META_DATA_ADDRESS_LO", 24, 31)],
        &[("META_DATA_ADDRESS_HI", 0, 31)],
    ];
    let bits = |text: &str| -> (u32, u32) {
        let last = text.rsplit([' ', ',']).next().unwrap_or("");
        let last = last.strip_prefix("lit(").and_then(|l| l.strip_suffix(')')).unwrap_or(last);
        let value = last.strip_prefix("0x").map_or_else(|| last.parse::<u32>().ok(), |h| u32::from_str_radix(h, 16).ok());
        let name = text.split(' ').next().unwrap_or("");
        match (name, value) {
            ("s_bfe_u32" | "s_bfe_i32", Some(v)) if (v >> 16 & 0x7f) > 0 => {
                let (at, n) = (v & 31, v >> 16 & 0x7f);
                (at, (at + n - 1).min(31))
            }
            ("s_and_b32", Some(v)) if v != 0 => (v.trailing_zeros(), 31 - v.leading_zeros()),
            ("s_lshr_b32", Some(v)) if v < 32 => (v, 31),
            _ => (0, 31),
        }
    };
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dump).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut seen = BTreeSet::new();
    let mut programs: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    let mut forms: BTreeMap<(u8, String), (u64, BTreeSet<u32>, String)> = BTreeMap::new();
    for dir in &dirs {
        for stage in stages(dir) {
            let id = program_id(&stage.code);
            if !seen.insert(id) {
                continue;
            }
            let Ok(reads) = pengvin_shader::spirv::tsharp_reads(&stage.code, stage.options.wave64) else {
                continue;
            };
            let row = programs.entry(stage.label).or_default();
            row.0 += 1;
            row.1 += u64::from(!reads.is_empty());
            for (load, at, word, text) in reads {
                let (lo, hi) = bits(&text);
                let named: Vec<&str> = FIELDS[word as usize].iter().filter(|&&(_, a, b)| a <= hi && lo <= b).map(|&(n, ..)| n).collect();
                let name = text.split(' ').next().unwrap_or("").to_owned();
                let key = (word, format!("{name} [{hi}:{lo}] {}", named.join("+")));
                let entry = forms.entry(key).or_insert_with(|| (0, BTreeSet::new(), String::new()));
                entry.0 += 1;
                entry.1.insert(id);
                if entry.2.is_empty() {
                    entry.2 = format!("{id:08x} {} of {}: T# loaded at {load:#x}, {text} at {at:#x}", stage.label, stage.pso);
                }
            }
        }
    }
    println!("stage\tprograms\tthat read a T# word other than as an image instruction's resource");
    for (label, (all, some)) in &programs {
        println!("{label}\t{all}\t{some}");
    }
    println!("reads\tprograms\tword\treader [bits] console fields\tfirst");
    let mut rows: Vec<_> = forms.into_iter().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1.1.len()));
    for ((word, form), (count, ids, first)) in rows {
        println!("{count}\t{}\t{word}\t{form}\t{first}", ids.len());
    }
}

fn regions(dump: &Path) {
    use std::collections::BTreeMap;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dump).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut seen = BTreeSet::new();
    let mut programs: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    let mut pairs: BTreeMap<(String, String), (u64, BTreeSet<u32>, String)> = BTreeMap::new();
    for dir in &dirs {
        for stage in stages(dir) {
            let id = program_id(&stage.code);
            if !seen.insert(id) {
                continue;
            }
            let Ok(reads) = pengvin_shader::spirv::region_reads(&stage.code, stage.options.wave64, stage.options.stage, stage.options.dispatch_threads) else {
                continue;
            };
            let row = programs.entry(stage.label).or_default();
            row.0 += 1;
            row.1 += u64::from(!reads.is_empty());
            for (wrote_at, writer, read_at, reader, reg) in reads {
                let generic = |n: &str| n.split('_').take(2).collect::<Vec<_>>().join("_");
                let entry = pairs.entry((generic(&writer), generic(&reader))).or_insert_with(|| (0, BTreeSet::new(), String::new()));
                entry.0 += 1;
                entry.1.insert(id);
                if entry.2.is_empty() {
                    entry.2 = format!("{id:08x} {} of {}: {writer} at {wrote_at:#x}, s{reg}, {reader} at {read_at:#x}", stage.label, stage.pso);
                }
            }
        }
    }
    println!("stage\tprograms\twith a divergent region that reads an SGPR it wrote");
    for (label, (all, some)) in &programs {
        println!("{label}\t{all}\t{some}");
    }
    let mut rows: Vec<_> = pairs.into_iter().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1.1.len()));
    println!("reads\tprograms\twriter -> reader\tfirst");
    for ((writer, reader), (count, ids, first)) in rows {
        println!("{count}\t{}\t{writer} -> {reader}\t{first}", ids.len());
    }
}

fn depth(dump: &Path, pipelines: bool) {
    use std::collections::BTreeMap;
    use pengvin_shader::native::DepthClass;
    struct Seen {
        class: DepthClass,
        stores: bool,
        depth: u64,
        stencil: u64,
        neither: u64,
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dump).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut programs: BTreeMap<(u32, u32), Option<Seen>> = BTreeMap::new();
    let mut rows: BTreeMap<(DepthClass, u32, bool, bool, bool), (u64, String)> = BTreeMap::new();
    if pipelines {
        println!("pipeline\tprogram\tDB_SHADER_CONTROL\tclass\tstores or atomics\twrites depth\twrites stencil");
    }
    for dir in &dirs {
        for stage in stages(dir) {
            if stage.label != "ps" {
                continue;
            }
            let id = program_id(&stage.code);
            let control = stage.options.db_shader_control;
            let seen = programs.entry((id, control)).or_insert_with(|| {
                let program = Program::new(&stage.code, stage.options.wave64).ok()?;
                let stores = program.insts.iter().any(|i| {
                    i.name().is_some_and(|n| {
                        (n.starts_with("buffer_") || n.starts_with("image_") || n.starts_with("global_") || n.starts_with("flat_") || n.starts_with("tbuffer_"))
                            && (n.contains("_store") || n.contains("_atomic"))
                    })
                });
                let class = DepthClass::of(control);
                let key = (class, control >> 4 & 3, control >> 6 & 1 != 0, control & 1 != 0, stores);
                rows.entry(key).or_insert_with(|| (0, format!("{id:08x} of {}", stage.pso))).0 += 1;
                Some(Seen { class, stores, depth: 0, stencil: 0, neither: 0 })
            });
            let (Some(seen), Some(state)) = (seen, render_state(dir)) else {
                continue;
            };
            let (depth, stencil) = (state.writes_depth(), state.writes_stencil());
            if depth {
                seen.depth += 1;
            } else if stencil {
                seen.stencil += 1;
            } else {
                seen.neither += 1;
            }
            if pipelines {
                println!("{}\t{id:08x}\t{control:#x}\t{}\t{}\t{}\t{}", stage.pso, seen.class.label(), u8::from(seen.stores), u8::from(depth), u8::from(stencil));
            }
        }
    }
    if pipelines {
        return;
    }
    println!("class\tDEPTH_BEFORE_SHADER\tZ_ORDER\tKILL_ENABLE\tZ_EXPORT_ENABLE\tstores or atomics\tpixel programs\tfirst");
    for ((class, order, kill, z, stores), (count, first)) in rows {
        println!("{}\t{}\t{order}\t{}\t{}\t{}\t{count}\t{first}", class.label(), u8::from(class == DepthClass::Declared), u8::from(kill), u8::from(z), u8::from(stores));
    }
    let mut classes: BTreeMap<DepthClass, [u64; 9]> = BTreeMap::new();
    for seen in programs.values().flatten() {
        let row = classes.entry(seen.class).or_default();
        let wrote = seen.depth + seen.stencil;
        for (at, add) in [
            (0, 1),
            (1, u64::from(seen.stores)),
            (2, u64::from(wrote != 0)),
            (3, u64::from(wrote == 0 && seen.neither != 0)),
            (4, u64::from(seen.depth != 0)),
            (5, u64::from(seen.depth == 0 && seen.stencil != 0)),
            (6, seen.depth),
            (7, seen.stencil),
            (8, seen.neither),
        ] {
            row[at] += add;
        }
    }
    println!();
    println!(
        "class\tpixel programs\tthat store\tin a pipeline that writes depth or stencil\tonly in pipelines that write neither\tin one that writes depth\tin one that writes stencil and none that writes depth\tpipelines that write depth\tpipelines that write stencil only\tpipelines that write neither"
    );
    for (class, row) in classes {
        println!("{}\t{}", class.label(), row.map(|n| n.to_string()).join("\t"));
    }
}

fn rounding(dump: &Path) {
    use std::collections::BTreeMap;
    use pengvin_shader::spirv::{HalfRounding, follows_half_rounding, half_results, half_rounding};
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dump).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut seen = BTreeSet::new();
    let mut rows: BTreeMap<(u8, bool, &'static str), (u64, String)> = BTreeMap::new();
    let mut left: BTreeMap<&'static str, (u64, u64, String)> = BTreeMap::new();
    let mut places: BTreeMap<&'static str, [u64; 4]> = BTreeMap::new();
    for dir in &dirs {
        for stage in stages(dir) {
            let id = program_id(&stage.code);
            if !seen.insert((id, stage.options.float_mode)) {
                continue;
            }
            let (Ok(program), Ok(rounding)) = (Program::new(&stage.code, stage.options.wave64), half_rounding(&stage.code, stage.options.wave64, stage.options.float_mode)) else {
                continue;
            };
            let writes = program.insts.iter().filter_map(|i| i.name()).any(|n| n == "s_round_mode" || n.starts_with("s_setreg"));
            let first = || format!("{id:08x} of {}", stage.pso);
            let how = match &rounding {
                HalfRounding::Nearest => "to nearest: the host's default",
                HalfRounding::TowardZero => "toward zero: the host's mode for the whole program",
                HalfRounding::Kept { left } if left.is_empty() => "both ways or not known: each rounded by the field before it",
                HalfRounding::Kept { .. } => "both ways or not known, with results left to nearest",
            };
            if matches!(rounding, HalfRounding::Kept { .. }) {
                for (_, name, field) in half_results(&stage.code, stage.options.wave64, stage.options.float_mode).unwrap_or_default() {
                    let by = match field {
                        Some(0) => 0,
                        Some(3) => 1,
                        None => 2,
                        Some(_) => 3,
                    };
                    places.entry(name).or_default()[by] += 1;
                }
            }
            rows.entry((stage.options.float_mode, writes, how)).or_insert_with(|| (0, first())).0 += 1;
            if let HalfRounding::Kept { left: places } = rounding {
                let mut programs = BTreeSet::new();
                for (_, name) in places {
                    let row = left.entry(name).or_insert_with(|| (0, 0, first()));
                    row.0 += u64::from(programs.insert(name));
                    row.1 += 1;
                }
            }
        }
    }
    println!("FLOAT_MODE\twrites MODE\thalf and double results\tprograms\tfirst");
    for ((mode, writes, how), (count, first)) in rows {
        println!("{mode:#04x}\t{}\t{how}\t{count}\t{first}", u8::from(writes));
    }
    println!("\nin the programs that round both ways or not known, places by the field before them:\ninstruction\tthe translation follows it\tto nearest\ttoward zero\tnot known\ttoward an infinity");
    for (name, [nearest, zero, unknown, other]) in places {
        println!("{name}\t{}\t{nearest}\t{zero}\t{unknown}\t{other}", u8::from(follows_half_rounding(name)));
    }
    println!("\nrounded to nearest where MODE does not hold that, or is not known:\ninstruction\tprograms\tplaces\tfirst");
    for (name, (programs, places, first)) in left {
        println!("{name}\t{programs}\t{places}\t{first}");
    }
}

fn partial(dump: &Path) {
    use std::collections::BTreeMap;
    use pengvin_shader::gfx10::Fields;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dump).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut seen = BTreeSet::new();
    let mut rows: BTreeMap<&str, [u64; 3]> = BTreeMap::new();
    for dir in &dirs {
        for stage in stages(dir) {
            let id = program_id(&stage.code);
            if !seen.insert(id) {
                continue;
            }
            let Ok(program) = Program::new(&stage.code, stage.options.wave64).map(|p| p.starting(stage.options.float_mode)) else {
                continue;
            };
            let lanes = if stage.options.wave64 { 64 } else { 32 };
            let threads: u32 = stage.options.workgroup_size.iter().map(|&t| t.max(1)).product();
            let row = rows.entry(stage.label).or_default();
            row[0] += 1;
            if threads.is_multiple_of(lanes) || stage.label == "ps" {
                continue;
            }
            row[1] += 1;
            let mut reads: BTreeMap<String, usize> = BTreeMap::new();
            for (inst, fields) in program.insts.iter().zip(&program.fields) {
                let name = inst.name().unwrap_or("?");
                let dpp = matches!(fields, Fields::Valu(v) if v.dpp.is_some());
                let cross = dpp
                    || name.starts_with("v_permlane")
                    || name == "v_readlane_b32"
                    || name.starts_with("ds_swizzle")
                    || name.starts_with("ds_bpermute")
                    || name.starts_with("ds_permute");
                if cross {
                    *reads.entry(if dpp { "dpp".to_owned() } else { name.to_owned() }).or_default() += 1;
                }
            }
            if !reads.is_empty() {
                row[2] += 1;
                let list: Vec<String> = reads.iter().map(|(n, k)| format!("{n} {k}")).collect();
                println!("{id:08x} {} of {}: wave{lanes}, {threads} threads, last wave {} of {lanes} lanes: {}", stage.label, stage.pso, threads % lanes, list.join(", "));
            }
        }
    }
    println!("stage\tprograms\tlast wave partly empty\tand reading other lanes");
    for (label, row) in rows {
        println!("{label}\t{}\t{}\t{}", row[0], row[1], row[2]);
    }
}

fn plain(text: &str) -> String {
    let text = text.replace("v_nop_xbox_data", "v_nop").replace(" src1_sel:BYTE_0", "");
    let text = if text.starts_with("v_nop") { "v_nop".to_owned() } else { text };
    let text = if text.starts_with("global_") { text.replace(", off", ", null") } else { text };
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn listing(root: &Path) {
    use std::collections::BTreeMap;
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
        if dir.join("listing.txt").exists() {
            found.push(dir.to_owned());
        }
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.path().is_dir() {
                walk(&entry.path(), found);
            }
        }
    }
    let mut dirs = Vec::new();
    walk(root, &mut dirs);
    dirs.sort();
    let (mut programs, mut same, mut differ, mut unread, mut outside) = (0, 0u64, 0u64, 0u64, 0u64);
    let mut by_name: BTreeMap<String, (u64, String, String, String)> = BTreeMap::new();
    for dir in &dirs {
        let text = std::fs::read_to_string(dir.join("listing.txt")).unwrap_or_default();
        let listed: Vec<(usize, &str)> = text
            .lines()
            .filter_map(|l| {
                let mut f = l.split('\t');
                Some((usize::from_str_radix(f.next()?, 16).ok()?, f.nth(1)?))
            })
            .collect();
        let mut cooked = stages(dir);
        if cooked.is_empty()
            && let Ok(code) = std::fs::read(dir.join("code.bin")) {
                let options = pengvin_shader::ShaderOptions { wave64: !dir.join("wave32").exists(), ..Default::default() };
                cooked.push(Stage { pso: dir.display().to_string(), label: "file", code, options });
            }
        for stage in cooked {
            programs += 1;
            let program = match Program::new(&stage.code, stage.options.wave64).map(|p| p.starting(stage.options.float_mode)) {
                Ok(p) => p,
                Err(e) => {
                    println!("{}: not read: {e}", dir.display());
                    unread += 1;
                    continue;
                }
            };
            let end = program.insts.last().map_or(0, |i| i.offset);
            for &(offset, theirs) in &listed {
                if theirs.starts_with("s_code_end") {
                    continue;
                }
                if offset > end || program.index(offset).is_none() && theirs.starts_with("s_nop") {
                    outside += 1;
                    continue;
                }
                let ours = program.index(offset).map(|i| program.insts[i].text(stage.options.wave64));
                let theirs = plain(theirs);
                match ours {
                    Some(ours) if plain(&ours) == theirs => same += 1,
                    other => {
                        differ += 1;
                        let name = theirs.split(' ').next().unwrap_or("?").to_owned();
                        let entry = by_name.entry(name).or_insert_with(|| {
                            (0, theirs.clone(), other.clone().unwrap_or_else(|| "no instruction starts there".into()), format!("{} at {offset:#x}", dir.display()))
                        });
                        entry.0 += 1;
                    }
                }
            }
        }
    }
    println!(
        "{programs} programs: {same} instructions read as the console compiler lists them, {differ} differently, {outside} lines outside the program (data after its end, padding no branch reaches), {unread} programs not read"
    );
    for (name, (count, theirs, ours, place)) in by_name {
        println!("{count}\t{name}\n\ttheirs: {theirs}\n\tours:   {ours}\n\tfirst:  {place}");
    }
}

const SILICON_USAGE: &str = "shader silicon cases|table|run|check|program ...
  cases [--dump DIR] [--cases FILE]   one case per encoding shape of the title's straight-line ALU instructions,
                                       its words as the dump has them, re-encoded on our own registers and literals
                                       into FILE (default tests/silicon/cases.txt)
  table [--cases FILE]                 cases from our opcode table, no dump needed: every straight-line ALU opcode
                                       of the plain encodings, VOP3 neg, abs, clamp and omod of the float ones, under
                                       the title's float mode and toward zero, into FILE (default tests/silicon/table.txt)
  run --runner PATH [--device NODE] [--out FILE] [--only NAME]... [--cases FILE]...
                                       --cases may repeat; without it, tests/silicon/cases.txt and table.txt
                                       every case on the gfx10.3 card through the runner at PATH, the fixture
                                       (inputs and the card's registers) into FILE, then the check of it
  run --interpreter [--out FILE]       the same with our interpreter running the wrapped program in the card's place:
                                       a test of the wrapper, which must agree everywhere; cases it refuses
                                       (singles toward zero) are counted and left out of the fixture
  check FILE... [--only NAME]...       every fixture replayed through the interpreter, by form; with --only, just
                                       those opcodes' forms, each register that differs listed with its inputs;
                                       a NAME no kept case of any FILE has stops the check (exit 2)
  --all                                with check: every form, agreeing ones too
  program synth OUT                    the synthetic whole program as a fixture into OUT
  program expect FIXTURE AFTER MASK    the fixture in the interpreter: its memory after the dispatch into AFTER, and
                                       a byte each into MASK, 0 not written, 1 written, 2 written but not known
  program job FIXTURE WARMUP ITERS OUT the fixture as a job for the card runner's dispatch";

fn silicon_programs(dump: &Path) -> Vec<(Vec<u8>, bool, u8)> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dump).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut seen = BTreeSet::new();
    let mut programs = Vec::new();
    for dir in &dirs {
        for stage in stages(dir) {
            if seen.insert(program_id(&stage.code)) {
                programs.push((stage.code, stage.options.wave64, stage.options.float_mode));
            }
        }
    }
    programs
}

fn silicon_report(fixture: &pengvin_shader::harness::silicon::Fixture, all: bool, only: &[String]) -> bool {
    use pengvin_shader::harness::silicon::{CLASSES, Form, NEAREST, Verdict, inputs_at, judge, lacks};
    print!("{}", fixture.info);
    let lacked = fixture.records.iter().filter(|r| lacks(&fixture.info, &r.case)).count();
    if lacked > 0 {
        println!("left out={lacked} cases of forms gfx10.3 lacks (#87), run before the list had them");
    }
    let mut by_form: BTreeMap<String, Form> = BTreeMap::new();
    for record in fixture.records.iter().filter(|r| !lacks(&fixture.info, &r.case) && (only.is_empty() || only.iter().any(|o| r.case.name() == o))) {
        let key = if record.case.mode == NEAREST { record.case.form.clone() } else { format!("{} (mode {:02x})", record.case.form, record.case.mode) };
        let judged = judge(record);
        if !only.is_empty()
            && let Ok(j) = &judged
        {
            for f in j.findings.iter().filter(|f| f.verdict == Verdict::Differs) {
                let lane = f.lane.map(|l| format!(" lane {l}")).unwrap_or_default();
                println!("{key}: {} group {}{lane}: card {:08x}, ours {:08x}; {}; inputs {}", f.what, f.group, f.card, f.ours, record.case.label(), inputs_at(record, f.group, f.lane));
            }
        }
        by_form.entry(key).or_default().add(record, judged);
    }
    let mut counts = [0usize; 5];
    let mut lines = Vec::new();
    for (name, form) in &by_form {
        let class = form.class();
        counts[class] += 1;
        if class == 0 && !all {
            continue;
        }
        let v = &form.verdicts;
        lines.push((class, format!(
            "{} {name}: {} cases, {} registers, {} differ, {} only in NaN bits, {} where ours is approximate",
            CLASSES[class], form.cases, form.compared, v[Verdict::Differs as usize], v[Verdict::NanBits as usize], v[Verdict::Approximate as usize]
        )));
        if let Some((_, e)) = &form.worst {
            lines.push((class, format!("  {e}")));
        }
        if let Some(r) = &form.refused {
            lines.push((class, format!("  {r}")));
        }
    }
    lines.sort_by_key(|l| std::cmp::Reverse(l.0));
    println!(
        "{} cases, {} forms (a mode other than the title's apart): {} agree on every register, {} differ only where our interpreter marks the value approximate, {} only in NaN bits, {} differ, {} our interpreter refuses with nothing that differs",
        by_form.values().map(|f| f.cases).sum::<usize>(),
        by_form.len(),
        counts[0],
        counts[1],
        counts[2],
        counts[3],
        counts[4]
    );
    for (_, l) in lines {
        println!("{l}");
    }
    !by_form.values().any(Form::differs)
}

fn silicon_program(args: &[String]) {
    use pengvin_shader::harness::silicon::program::{KNOWN, SHIPPED_GROUPS, SHIPPED_TURNS, STEPS, UNKNOWN, Whole, synthetic};
    let read = |path: &str| -> Whole {
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| fail(&format!("{path}: {e}")));
        Whole::parse(&text).unwrap_or_else(|e| fail(&format!("{path}: {e}")))
    };
    let write = |path: &Path, bytes: &[u8]| {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(path, bytes).unwrap_or_else(|e| fail(&format!("{}: {e}", path.display())));
    };
    let header = |by: &str| format!("# a whole program: written by `shader silicon program {by}`\n");
    let refuse = |w: &Whole| {
        let why = w.refusals();
        if !why.is_empty() {
            fail(&format!("{}: not a fixture the runner and the harness can run as it is:\n  {}", w.name, why.join("\n  ")));
        }
    };
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["synth", out] => {
            let path = PathBuf::from(out);
            let w = synthetic(SHIPPED_GROUPS, SHIPPED_TURNS);
            write(&path, format!("{}{}", header("synth"), w.text()).as_bytes());
            println!("{}: {} words, {} bytes of memory, into {}", w.name, w.code.len(), w.memory_bytes(), path.display());
        }
        ["expect", fixture, after, mask] => {
            let w = read(fixture);
            refuse(&w);
            let started = std::time::Instant::now();
            let e = w.expect(STEPS).unwrap_or_else(|e| fail(&format!("{fixture}: {e}")));
            write(Path::new(after), &e.after);
            write(Path::new(mask), &e.mask);
            let known = e.mask.iter().filter(|&&m| m == KNOWN).count();
            let unknown = e.mask.iter().filter(|&&m| m == UNKNOWN).count();
            println!(
                "waves={} steps={} known_bytes={known} unknown_bytes={unknown} seconds={:.1}",
                e.waves,
                e.steps,
                started.elapsed().as_secs_f64()
            );
        }
        ["job", fixture, warmup, iters, out] => {
            let w = read(fixture);
            let count = |v: &str| v.parse::<u32>().unwrap_or_else(|_| fail(&format!("{v}: not a count")));
            let job = w.job(count(warmup), count(iters)).unwrap_or_else(|e| fail(&format!("{fixture}: {e}")));
            write(Path::new(out), &job);
        }
        _ => fail(SILICON_USAGE),
    }
}

fn silicon(args: &[String]) {
    if args.first().map(String::as_str) == Some("program") {
        return silicon_program(&args[1..]);
    }
    use pengvin_shader::harness::silicon::{Case, Fixture, Layout, MISSING_ON_GFX103, Record, Runner, cases_from, groups, input, interpret_wrapped, lacks, only_selects, parse_cases, reference, table_cases, wrap};
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    let mut dump = root.join("local/pso-dump");
    let mut cases_paths: Vec<PathBuf> = Vec::new();
    let (mut out, mut runner, mut device, mut interpreter, mut all) = (None, None, None, false, false);
    let mut only: Vec<String> = Vec::new();
    let mut files = Vec::new();
    let what = args.first().map(String::as_str).unwrap_or_else(|| fail(SILICON_USAGE));
    let mut k = 1;
    while k < args.len() {
        let value = |k: usize| args.get(k + 1).unwrap_or_else(|| fail(SILICON_USAGE)).clone();
        match args[k].as_str() {
            "--dump" => dump = PathBuf::from(value(k)),
            "--cases" => cases_paths.push(PathBuf::from(value(k))),
            "--out" => out = Some(PathBuf::from(value(k))),
            "--runner" => runner = Some(value(k)),
            "--device" => device = Some(value(k)),
            "--only" => only.push(value(k)),
            "--interpreter" | "--all" => {
                if args[k] == "--all" {
                    all = true;
                } else {
                    interpreter = true;
                }
                k += 1;
                continue;
            }
            f if !f.starts_with("--") => {
                files.push(PathBuf::from(f));
                k += 1;
                continue;
            }
            _ => fail(SILICON_USAGE),
        }
        k += 2;
    }
    let write_cases = |path: &Path, cases: &[Case], by: &str| {
        let mut text = format!("# form, wave size, float mode, words, note: written by `shader silicon {by}`\n");
        for c in cases {
            text.push_str(&c.line());
            text.push('\n');
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(path, text).unwrap_or_else(|e| fail(&format!("{}: {e}", path.display())));
        let forms: BTreeSet<&str> = cases.iter().map(|c| c.form.as_str()).collect();
        println!("{} cases over {} forms into {}", cases.len(), forms.len(), path.display());
    };
    match what {
        "table" => {
            let path = cases_paths.first().cloned().unwrap_or_else(|| root.join("tests/silicon/table.txt"));
            write_cases(&path, &table_cases(), "table");
        }
        "cases" => {
            let cases_path = cases_paths.first().cloned().unwrap_or_else(|| root.join("tests/silicon/cases.txt"));
            let (cases, skipped) = cases_from(silicon_programs(&dump));
            if cases.is_empty() {
                fail("no programs in the dump");
            }
            write_cases(&cases_path, &cases, "cases");
            for (why, n) in skipped {
                println!("not cases: {n} instructions of {why}");
            }
        }
        "run" => {
            if cases_paths.is_empty() {
                cases_paths = vec![root.join("tests/silicon/cases.txt"), root.join("tests/silicon/table.txt")];
            }
            let mut parsed: Vec<Case> = Vec::new();
            for path in &cases_paths {
                let text = std::fs::read_to_string(path).unwrap_or_else(|e| fail(&format!("{}: {e}", path.display())));
                parsed.extend(parse_cases(&text).unwrap_or_else(|e| fail(&format!("{}: {e}", path.display()))));
            }
            let runs: Vec<&str> = parsed.iter().map(Case::name).filter(|n| interpreter || !MISSING_ON_GFX103.contains(n)).collect();
            let read: Vec<String> = cases_paths.iter().map(|p| p.display().to_string()).collect();
            only_selects(&only, &runs).unwrap_or_else(|e| fail(&format!("{e} to run in {}", read.join(", "))));
            let cases: Vec<Case> = parsed.into_iter().filter(|c| only.is_empty() || only.iter().any(|o| c.name() == o)).collect();
            let mut card = if interpreter {
                None
            } else {
                let path = runner.as_deref().unwrap_or_else(|| fail("run needs --runner PATH or --interpreter"));
                Some(Runner::start(path, device.as_deref()).unwrap_or_else(|e| fail(&e)))
            };
            let info = card.as_ref().map(|c| c.info.clone()).unwrap_or_else(|| "card=interpreter, the wrapped program run by our interpreter in the card's place\n".into());
            let gfx = info.lines().find_map(|l| l.strip_prefix("gfx=")).unwrap_or("interpreter").to_owned();
            let out = out.unwrap_or_else(|| root.join(format!("local/silicon-{gfx}.gz")));
            let mut records = Vec::new();
            let (mut missing, mut stopped) = (0, None);
            let mut refused: BTreeMap<String, usize> = BTreeMap::new();
            for (n, case) in cases.iter().enumerate() {
                if lacks(&info, case) {
                    missing += 1;
                    continue;
                }
                let built = Layout::of(case).and_then(|l| wrap(case, &l).map(|w| (l, w)));
                let (layout, wrapped) = built.unwrap_or_else(|e| fail(&format!("{}: {e}", case.label())));
                let half = layout.half();
                let count = groups(case);
                let mut data = Vec::with_capacity(count * half * 2);
                for g in 0..count {
                    data.extend(input(case, &layout, g).unwrap_or_else(|e| fail(&e)));
                    data.extend(std::iter::repeat_n(0xCD, half));
                }
                let result = match card.as_mut() {
                    Some(c) => c.run(&wrapped, case.wave64, count, &data),
                    None => data.chunks_mut(half * 2).try_for_each(|b| interpret_wrapped(case, &layout, &wrapped, b)).map(|_| data.clone()),
                };
                match result {
                    Ok(back) => {
                        let groups = back.chunks(half * 2).map(|b| (b[..half].to_vec(), b[half..].to_vec())).collect();
                        records.push(Record { case: case.clone(), layout, groups });
                    }
                    Err(e) => {
                        let ours = card.is_none().then(|| (0..count).find_map(|g| input(case, &layout, g).and_then(|i| reference(case, &layout, &i)).ok().and_then(|r| r.refused))).flatten();
                        if let Some(why) = ours {
                            *refused.entry(why).or_default() += 1;
                            continue;
                        }
                        stopped = Some(format!("stopped at case {} of {}, {}: {e}", n + 1, cases.len(), case.label()));
                        break;
                    }
                }
                if (n + 1) % 500 == 0 {
                    eprintln!("{} of {} cases", n + 1, cases.len());
                }
            }
            drop(card.take());
            let mut info = info;
            let commit = std::process::Command::new("git").arg("-C").arg(&root).args(["rev-parse", "--short=12", "HEAD"]).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_default();
            info.push_str(&format!("commit={commit}\ncases={} of {}\n", records.len(), cases.len()));
            if missing > 0 {
                info.push_str(&format!("not run={missing} cases of forms gfx10.3 lacks (#87)\n"));
            }
            for (why, n) in &refused {
                info.push_str(&format!("not run={n} cases our interpreter refuses: {why}\n"));
            }
            if let Some(s) = &stopped {
                info.push_str(&format!("STOPPED: {s}\n"));
            }
            let fixture = Fixture { info, records };
            if let Some(dir) = out.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            std::fs::write(&out, fixture.encode()).unwrap_or_else(|e| fail(&format!("{}: {e}", out.display())));
            silicon_report(&fixture, all, &[]);
            println!("fixture: {}", out.display());
            if stopped.is_some() {
                std::process::exit(3);
            }
        }
        "check" => {
            if files.is_empty() {
                fail(SILICON_USAGE);
            }
            let fixtures: Vec<Fixture> = files
                .iter()
                .map(|f| {
                    let bytes = std::fs::read(f).unwrap_or_else(|e| fail(&format!("{}: {e}", f.display())));
                    Fixture::decode(&bytes).unwrap_or_else(|e| fail(&format!("{}: {e}", f.display())))
                })
                .collect();
            let kept: Vec<&str> = fixtures.iter().flat_map(|x| x.records.iter().filter(|r| !lacks(&x.info, &r.case)).map(|r| r.case.name())).collect();
            let read: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
            only_selects(&only, &kept).unwrap_or_else(|e| fail(&format!("{e} to check in {}", read.join(", "))));
            let mut agree = true;
            for (f, fixture) in files.iter().zip(&fixtures) {
                println!("== {}", f.display());
                agree &= silicon_report(fixture, all, &only);
            }
            if !agree {
                std::process::exit(1);
            }
        }
        _ => fail(SILICON_USAGE),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("listing") {
        return listing(Path::new(args.get(1).unwrap_or_else(|| fail(USAGE))));
    }
    if args.first().map(String::as_str) == Some("silicon") {
        return silicon(&args[1..]);
    }
    let mut what = None;
    let mut dump = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../local/pso-dump"));
    let mut label = None;
    let mut at = None;
    let mut around = 24;
    let mut places = Vec::new();
    let mut uses = None;
    let mut tested = None;
    let mut cases = Vec::new();
    let mut spirv = None;
    let mut plain = false;
    let mut counted = false;
    let mut full_buffers = false;
    let mut pipelines = false;
    let mut quad_mask = false;
    let mut table_constants = false;
    let mut host_gfx = pengvin_shader::HostGfx::Gfx12;
    let mut ray_nodes = None;
    let mut k = 0;
    while k < args.len() {
        let value = |k: usize| args.get(k + 1).unwrap_or_else(|| fail(USAGE)).clone();
        match args[k].as_str() {
            "--dump" => dump = PathBuf::from(value(k)),
            "--stage" => label = Some(value(k)),
            "--at" => at = Some(hex(&value(k)).unwrap_or_else(|| fail(USAGE))),
            "--around" => around = value(k).parse().unwrap_or_else(|_| fail(USAGE)),
            "--writers" => places.push(value(k)),
            "--uses" => uses = Some(value(k)),
            "--tested" => tested = Some(PathBuf::from(value(k))),
            "--case" => cases.push(value(k)),
            "--spirv" => spirv = Some(PathBuf::from(value(k))),
            "--host" => {
                host_gfx = match value(k).as_str() {
                    "gfx103" | "gfx10_3" => pengvin_shader::HostGfx::Gfx10_3,
                    "gfx11" => pengvin_shader::HostGfx::Gfx11,
                    "gfx12" => pengvin_shader::HostGfx::Gfx12,
                    _ => fail(USAGE),
                }
            }
            "--ray-nodes" => {
                ray_nodes = Some(match value(k).as_str() {
                    "native" => pengvin_shader::RayNodes::Native,
                    "lowered" => pengvin_shader::RayNodes::Lowered,
                    "structures" => pengvin_shader::RayNodes::Structures,
                    _ => fail(USAGE),
                })
            }
            "--plain" | "--counted" | "--full-buffers" | "--pipelines" | "--quad-mask" | "--table-constants" => {
                match args[k].as_str() {
                    "--plain" => plain = true,
                    "--full-buffers" => full_buffers = true,
                    "--pipelines" => pipelines = true,
                    "--quad-mask" => quad_mask = true,
                    "--table-constants" => table_constants = true,
                    _ => counted = true,
                }
                k += 1;
                continue;
            }
            first if what.is_none() && !first.starts_with("--") => {
                what = Some(first.to_owned());
                k += 1;
                continue;
            }
            _ => fail(USAGE),
        }
        k += 2;
    }
    let Some(what) = what else { fail(USAGE) };
    if let Some(tested) = tested {
        if what != "census" || uses.is_some() {
            fail("--tested applies to census without --uses");
        }
        return census_coverage(&dump, &tested, &cases);
    }
    if !cases.is_empty() {
        fail("--case needs --tested");
    }
    if what == "census" {
        return census(&dump, uses.as_deref());
    }
    if what == "wholewave" {
        return wholewave(&dump);
    }
    if what == "partial" {
        return partial(&dump);
    }
    if what == "depth" {
        return depth(&dump, pipelines);
    }
    if what == "rounding" {
        return rounding(&dump);
    }
    if what == "regions" {
        return regions(&dump);
    }
    if what == "barriers" {
        return barriers(&dump);
    }
    if what == "tsharp" {
        return tsharp(&dump);
    }
    if what == "rayquery" {
        return rayquery(&dump);
    }
    let path = Path::new(&what);
    let mut found: Vec<Stage> = if path.is_dir() {
        stages(path)
    } else if path.is_file() {
        let code = std::fs::read(path).unwrap_or_else(|e| fail(&format!("{what}: {e}")));
        if code.starts_with(b"DXBC") {
            container_stages(&code, &what)
        } else {
            let options = pengvin_shader::ShaderOptions { wave64: label.as_deref() != Some("ps32"), ..Default::default() };
            vec![Stage { pso: what.clone(), label: "file", code, options }]
        }
    } else {
        let Some(id) = (what.len() == 8).then(|| u32::from_str_radix(&what, 16).ok()).flatten() else { fail(USAGE) };
        let known = index(&dump);
        let psos: BTreeSet<&String> = known.iter().filter(|(i, ..)| *i == id).map(|(.., pso)| pso).collect();
        if psos.is_empty() {
            fail(&format!("no program {what} among the {} of {}", known.len(), dump.display()));
        }
        if psos.len() > 1 {
            println!("{} pipelines hold this program: {}", psos.len(), psos.iter().take(6).map(|p| p.as_str()).collect::<Vec<_>>().join(" "));
        }
        let first = psos.iter().next().unwrap();
        stages(&dump.join(first)).into_iter().filter(|s| program_id(&s.code) == id).take(1).collect()
    };
    if let Some(label) = &label {
        found.retain(|s| s.label == label || s.label == "file");
    }
    if found.is_empty() {
        fail(&format!("{what}: no such stage"));
    }
    for (n, stage) in found.into_iter().enumerate() {
        if let Some(file) = &spirv {
            let file = if n == 0 { file.clone() } else { PathBuf::from(format!("{}.{n}", file.display())) };
            let mut options = pengvin_shader::ShaderOptions {
                target: pengvin_shader::Target {
                    gfx: host_gfx,
                    gfx11_native_buffers: host_gfx == pengvin_shader::HostGfx::Gfx11,
                    gfx11_mix_flushes_denormals: host_gfx == pengvin_shader::HostGfx::Gfx11,
                    ray_nodes: ray_nodes.unwrap_or(stage.options.target.ray_nodes),
                    ..stage.options.target
                },
                full_buffers,
                strip_custom_ext_for_validation: plain,
                ..stage.options.clone()
            };
            if table_constants {
                let dir = if path.is_dir() { path.to_path_buf() } else { dump.join(&stage.pso) };
                options.table_cbvs = pengvin_shader::spirv::table_cbv_resources(&used_resources(&dir, stage.label)).into();
            }
            options.dispatch_threads |= counted;
            options.target.quad_mask_word |= quad_mask;
            let made = pengvin_shader::translate_gfx10_to_spirv(&stage.code, &options).unwrap_or_else(|e| fail(&format!("{}: {e}", stage.pso)));
            let bytes: Vec<u8> = made.words.iter().flat_map(|w| w.to_le_bytes()).collect();
            std::fs::write(&file, bytes).unwrap_or_else(|e| fail(&format!("{}: {e}", file.display())));
            println!("wrote {} ({} stage, {} words)", file.display(), stage.label, made.words.len());
        }
        let wave64 = stage.options.wave64;
        let program = Program::new(&stage.code, wave64).unwrap_or_else(|e| fail(&format!("{}: {e}", stage.pso)));
        println!(
            "program {:08x} {} of {}: {} bytes, {} instructions, wave{}, threads {:?}, {} user SGPRs, LDS {} bytes",
            program_id(&stage.code),
            stage.label,
            stage.pso,
            stage.code.len(),
            program.insts.len(),
            if wave64 { 64 } else { 32 },
            stage.options.workgroup_size,
            stage.options.user_sgpr_count,
            stage.options.lds_bytes,
        );
        let (from, to) = match at {
            Some(offset) => {
                let Some(i) = program.index(offset) else { fail(&format!("no instruction starts at {offset:#x}")) };
                (i.saturating_sub(around), (i + 8).min(program.insts.len() - 1))
            }
            None => (0, program.insts.len() - 1),
        };
        for inst in &program.insts[from..=to] {
            let mark = if at == Some(inst.offset) { ">" } else { " " };
            println!("{mark} {:#07x} {}", inst.offset, inst.text(wave64));
        }
        if let Some(offset) = at {
            let end = program.index(offset).unwrap();
            for place in &places {
                println!("writers of {place} before {offset:#x}:");
                for i in writers(&program, end.saturating_sub(1), place) {
                    println!("  {:#07x} {}", program.insts[i].offset, program.insts[i].text(wave64));
                }
            }
        }
    }
}
