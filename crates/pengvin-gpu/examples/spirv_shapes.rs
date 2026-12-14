use std::collections::HashSet;
use std::time::Duration;

use pengvin_shader::SpirvShape;

fn main() {
    let usage = || -> ! {
        eprintln!("usage: spirv_shapes GAME_DIR [--target native|nvidia]");
        std::process::exit(2);
    };
    let mut args = std::env::args_os().skip(1);
    let Some(game) = args.next() else { usage() };
    match (args.next(), args.next(), args.next()) {
        (None, None, None) => {}
        (Some(flag), Some(name), None) if flag == "--target" => {
            let Some(named) = name.to_str().and_then(pengvin_gpu::d3d12x::precompile::named_target) else { usage() };
            pengvin_gpu::d3d12x::precompile::translate_for(named);
        }
        _ => usage(),
    }
    let mut seen = HashSet::new();
    let mut stages: Vec<([u8; 32], Duration, SpirvShape)> = Vec::new();
    let jobs = pengvin_gpu::d3d12x::precompile::translation_requests(
        game.as_ref(),
        false,
        |_, key, translate| {
            if seen.insert(key) {
                let (took, words) = translate();
                stages.push((key, took, pengvin_shader::spirv_shape(&words)));
            }
        },
    );
    let jobs = match jobs {
        Ok(n) => n,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    stages.sort_by(|a, b| b.2.words.cmp(&a.2.words).then_with(|| a.0.cmp(&b.0)));
    println!(
        "key\tms\twords\tblocks\tphis\tdead_phis\tselects\tredundant_selects\tunreachable\tdroppable"
    );
    let mut total = SpirvShape::default();
    let mut took = Duration::ZERO;
    let mut failed = 0usize;
    let mut with_dead = 0usize;
    for (key, ms, s) in &stages {
        if s.words == 0 {
            failed += 1;
            continue;
        }
        if s.dead_phis + s.redundant_selects + s.droppable_blocks > 0 {
            with_dead += 1;
        }
        total.add(s);
        took += *ms;
        println!(
            "{}\t{:.2}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            key.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            ms.as_secs_f64() * 1000.0,
            s.words,
            s.blocks,
            s.phis,
            s.dead_phis,
            s.selects,
            s.redundant_selects,
            s.unreachable_blocks,
            s.droppable_blocks
        );
    }
    eprintln!(
        "{jobs} jobs, {} distinct stages ({failed} failed to translate), {:.1} s translating on one thread",
        stages.len(),
        took.as_secs_f64()
    );
    eprintln!("all stages: {total}");
    eprintln!("stages with a dead Phi, a redundant select or a droppable block: {with_dead}");
}
