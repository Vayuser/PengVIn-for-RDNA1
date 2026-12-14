const OP_FUNCTION: u32 = 54;
const OP_FUNCTION_CALL: u32 = 57;
const OP_U_MUL_EXTENDED: u32 = 151;

fn main() {
    let target = pengvin_gpu::d3d12x::precompile::named_target("nvidia").expect("nvidia target");
    if std::env::args_os().len() == 1 {
        sites(&target);
        return;
    }
    for dir in std::env::args_os().skip(1) {
        let dir = std::path::PathBuf::from(dir);
        let stages = pengvin_shader::harness::corpus::stages(&dir);
        if stages.is_empty() {
            eprintln!("{}: no stages", dir.display());
        }
        for s in stages {
            let mut opts = s.options;
            opts.target = target;
            let module = match pengvin_shader::translate_gfx10_to_spirv(&s.code, &opts) {
                Ok(m) => m,
                Err(e) => {
                    println!("{} {}: {e}", dir.display(), s.label);
                    continue;
                }
            };
            let words = &module.words;
            let (mut functions, mut calls) = (Vec::<(u32, usize)>::new(), 0);
            for (op, at) in instructions(words) {
                match op {
                    OP_FUNCTION => functions.push((words[at + 2], 0)),
                    OP_FUNCTION_CALL => calls += 1,
                    OP_U_MUL_EXTENDED => functions.last_mut().expect("in a function").1 += 1,
                    _ => {}
                }
            }
            let total: usize = functions.iter().map(|f| f.1).sum();
            println!(
                "{} {} id {:08x} words {} OpUMulExtended {} OpFunctionCall {} OpUMulExtended per function {}",
                dir.file_name().unwrap().to_string_lossy(),
                s.label,
                pengvin_shader::spirv::program_id(&s.code),
                words.len(),
                total,
                calls,
                per_function(&functions)
            );
        }
    }
}

fn sites(target: &pengvin_shader::Target) {
    use pengvin_shader::harness::asm::{Arg, Mods, assemble, program};
    let a = |name: &str, dst: u8, src: &[Arg]| {
        assemble(name, Some(Arg::V(dst)), src, Mods::default()).unwrap()
    };
    for (name, srcs) in [
        ("v_add_f32", 2),
        ("v_mul_f32", 2),
        ("v_mad_f32", 3),
        ("v_mul_legacy_f32", 2),
    ] {
        let mut insns = vec![
            a("v_mov_b32", 6, &[Arg::Lit(0x1000_0000)]),
            a("v_mov_b32", 7, &[Arg::Lit(0)]),
        ];
        for k in 0..3u32 {
            insns.push(vec![
                0xdc30_8000 | (4 * k),
                ((1 + k) << 24) | (0x7d << 16) | 6,
            ]);
        }
        let src: Vec<Arg> = (1..=srcs).map(Arg::V).collect();
        insns.push(a(name, 0, &src));
        insns.push(vec![0xdc70_8000, 0x007d_0006]);
        let opts = pengvin_shader::ShaderOptions {
            stage: pengvin_shader::ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            target: *target,
            ..pengvin_shader::ShaderOptions::default()
        };
        let module = pengvin_shader::translate_gfx10_to_spirv(&program(&insns), &opts).unwrap();
        let words = &module.words;
        let mut functions: Vec<(u32, usize)> = Vec::new();
        for (op, at) in instructions(words) {
            if op == OP_FUNCTION {
                functions.push((words[at + 2], 0));
            }
            if let Some(f) = functions.last_mut() {
                f.1 += 1;
            }
        }
        println!(
            "{name} words {} instructions per function {}",
            words.len(),
            per_function(&functions)
        );
        if let Some(path) = std::env::var_os("SETTLE_DUMP") {
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            std::fs::write(format!("{}.{name}.spv", path.to_string_lossy()), bytes).unwrap();
        }
    }
}

fn instructions(words: &[u32]) -> impl Iterator<Item = (u32, usize)> + '_ {
    let mut at = 5;
    std::iter::from_fn(move || {
        let first = *words.get(at)?;
        let here = at;
        at += ((first >> 16) as usize).max(1);
        Some((first & 0xffff, here))
    })
}

fn per_function(functions: &[(u32, usize)]) -> String {
    let parts: Vec<String> = functions
        .iter()
        .map(|(id, n)| format!("%{id}:{n}"))
        .collect();
    parts.join(" ")
}
