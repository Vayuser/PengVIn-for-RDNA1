use std::{collections::BTreeMap, path::Path};
use pengvin_shader::{FourCC, gfx10, native::native_programs};

fn main() -> std::process::ExitCode {
    let mut args = std::env::args_os().skip(1);
    let (Some(game), Some(prefix)) = (args.next(), args.next()) else {
        eprintln!("usage: shipped_ops GAME_DIR ENTRY_PREFIX");
        return std::process::ExitCode::FAILURE;
    };
    let prefix = prefix.to_str().unwrap_or_default().to_owned();
    let result = pengvin_gpu::d3d12x::precompile::visit_shipped_shaders(
        Path::new(&game),
        &prefix,
        |name, container| {
            let container = match container {
                Ok(container) => container,
                Err(why) => return eprintln!("{name}: {why}"),
            };
            let Some(dxil) = container.part(FourCC(*b"DXIL")) else {
                return eprintln!("{name}: no DXIL part");
            };
            let programs = match native_programs(dxil.data) {
                Ok(programs) => programs,
                Err(why) => return eprintln!("{name}: {why}"),
            };
            for program in programs {
                let Ok(instructions) = gfx10::decode(&program.code) else {
                    eprintln!("{name} {:?}: decode failed", program.stage);
                    continue;
                };
                let mut counts = BTreeMap::<String, usize>::new();
                for inst in &instructions {
                    let op = inst.name().unwrap_or("?");
                    let a16 = op.ends_with("_intersect_ray")
                        && matches!(inst.fields(false), gfx10::Fields::Image { a16: true, .. });
                    let op = if a16 { format!("{op} a16") } else { op.to_owned() };
                    *counts.entry(op).or_default() += 1;
                }
                for (op, n) in counts {
                    println!("{name}\t{:?}\t{op}\t{n}", program.stage);
                }
            }
        },
    );
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            std::process::ExitCode::FAILURE
        }
    }
}
