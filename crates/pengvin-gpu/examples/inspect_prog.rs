use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};
use pengvin_shader::{
    FourCC, gfx10,
    native::{HwStage, native_programs},
    spirv::{
        Addresses, Descriptors, RayNodes, ShaderOptions, Target, Wave64, program_id,
        translate_gfx10_to_spirv,
    },
};

#[allow(dead_code)]
#[path = "../src/d3d12x/shipped.rs"]
mod shipped;

fn dump_prog(out: &Path, id: u32, name: &str, p: &pengvin_shader::NativeProgram) {
    let mut asm = format!("// program={id:08x} stage={:?} wave64={} vgprs={} name={name}\n", p.stage, p.wave64, p.vgprs);
    asm.push_str("// used resources:\n");
    for r in &p.used {
        asm.push_str(&format!(
            "//   {:?} root={:?} ud={} slot={} table_off={} dwords={} stride={} lb={}\n",
            r.kind, r.root, r.user_data, r.slot, r.table_offset_dwords, r.dwords, r.stride, r.lower_bound
        ));
    }
    if let Ok(insts) = gfx10::decode(&p.code) {
        for inst in &insts {
            asm.push_str(&format!("{:04x}: {}\n", inst.offset, inst.text(p.wave64)));
        }
    }
    let _ = std::fs::write(out.join(format!("{id:08x}.gfx10.txt")), asm);

    let mut opts = ShaderOptions::from_native(p);
    opts.target = Target {
        descriptors: Descriptors::Raw,
        addresses: Addresses::Identity,
        wave64: Wave64::Native,
        ray_nodes: RayNodes::Lowered,
        ..opts.target
    };
    opts.strip_custom_ext_for_validation = false;
    match translate_gfx10_to_spirv(&p.code, &opts) {
        Ok(c) => {
            let bytes: Vec<u8> = c.words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let _ = std::fs::write(out.join(format!("{id:08x}.spv")), bytes);
            println!("DUMPED {id:08x} ({name}) words={}", c.words.len());
        }
        Err(e) => println!("TRANSLATE_ERR {id:08x} ({name}): {e}"),
    }
}

fn main() {
    let game = std::env::args().nth(1).unwrap_or_else(|| "/mnt/gta/GTAVI_Xbox_1.0.2.1".into());
    let out = std::env::args().nth(2).unwrap_or_else(|| "/mnt/gta/pengvin/tmp/inspect".into());
    let out_dir = Path::new(&out);
    std::fs::create_dir_all(out_dir).unwrap();

    let wants: HashSet<u32> = std::env::args().skip(3)
        .filter_map(|a| u32::from_str_radix(a.trim_start_matches("0x"), 16).ok())
        .chain([0x1793168f, 0x7092fb0d, 0x845c3237, 0xc4018d7b, 0x73202205, 0xf5ac780e, 0xc778b5f2])
        .collect();
    let mut by_hash = HashMap::<[u8; 16], String>::new();
    let mut dumped = HashSet::<u32>::new();
    let mut forward_names: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    let interesting = |s: &str| {
        let l = s.to_ascii_lowercase();
        ["eye", "cornea", "hair", "groom", "brow", "lash", "skin", "face", "sss", "subsurface",
         "screenprobe", "radiance", "irradiance", "diffuse", "motionblur", "foliage", "bloom", "inscatter"]
            .iter()
            .any(|k| l.contains(k))
    };

    shipped::visit_named_containers(Path::new(&game), "", |name, container| {
        let Ok(c) = container else { return };
        if let Some(h) = c.part(pengvin_shader::FourCC(*b"HASH")).and_then(|p| p.data.get(4..20)) {
            if let Ok(arr) = <[u8; 16]>::try_from(h) {
                by_hash.entry(arr).or_insert_with(|| name.to_owned());
            }
        }
        let Some(part) = pengvin_shader::selected_native_part(&c) else { return };
        let Ok(progs) = native_programs(part.data) else { return };
        for p in &progs {
            let id = program_id(&p.code);
            if wants.contains(&id) && dumped.insert(id) {
                dump_prog(out_dir, id, name, p);
            }
            if interesting(name) {
                let res_summary: String = p
                    .used
                    .iter()
                    .take(12)
                    .map(|r| format!("{:?}@{}", r.kind, r.table_offset_dwords))
                    .collect::<Vec<_>>()
                    .join(",");
                forward_names
                    .entry(name.to_owned())
                    .or_default()
                    .push((format!("{id:08x}:{:?}:w{}", p.stage, if p.wave64 { 64 } else { 32 }), res_summary));
            }
        }
    })
    .unwrap();

    let db = shipped::Shipped::open(Path::new(&game)).unwrap();
    for k in 0..db.compute_count() {
        let c = db.compute(k).unwrap();
        let name = shipped::source_hash(c.meta).and_then(|h| by_hash.get(&h).cloned()).unwrap_or_default();
        let Some(p) = [None, Some(0x0100_0000u32), Some(0x400), Some(0x800), Some(0xc00)]
            .into_iter()
            .find_map(|f| pengvin_shader::fspx_compute_slices(c.packet, c.hash, c.code, c.meta, f).ok())
        else {
            continue;
        };
        let id = program_id(&p.code);
        if wants.contains(&id) && dumped.insert(id) {
            dump_prog(out_dir, id, &name, &p);
        }
    }

    let mut report = String::new();
    for (name, items) in &forward_names {
        report.push_str(&format!("{name} -> {items:?}\n"));
    }
    let _ = std::fs::write(out_dir.join("interesting_shaders.txt"), report);
    println!("Done: dumped={} programs, interesting_names={}", dumped.len(), forward_names.len());
}

