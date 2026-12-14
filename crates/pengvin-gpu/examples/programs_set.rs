fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let Some(game) = args.next() else {
        eprintln!("usage: programs_set GAME_DIR [JOURNAL_DIR...]");
        std::process::exit(2);
    };
    let set = pengvin_gpu::d3d12x::precompile::program_set(game.as_ref()).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    println!(
        "shaders.rpf: {} graphics, {} compute entries",
        set.graphics_entries, set.compute_entries
    );
    println!(
        "the set: {} graphics programs, {} compute programs ({} entries with stages we do not translate, {} unreadable)",
        set.graphics.len(),
        set.compute.len(),
        set.other_stages,
        set.unreadable.len()
    );
    println!(
        "stage binaries {} in {} stage sets, code blobs {}",
        set.stage_binaries, set.stage_sets, set.code_blobs
    );
    println!("hash {}", hex(&set.hash));
    for (kind, k, why) in set.unreadable.iter().take(5) {
        println!("unreadable {kind} {k}: {why}");
    }
    let mut outside = 0;
    let args: Vec<std::ffi::OsString> = args.collect();
    let containers = args.first().is_some_and(|a| a == "--containers");
    let args = &args[usize::from(containers)..];
    if containers {
        let journals: Vec<&std::path::Path> = args.iter().map(|a| a.as_ref()).collect();
        match pengvin_gpu::d3d12x::precompile::container_census(game.as_ref(), &journals) {
            Ok(c) => {
                println!(
                    "containers: {} without HASH, {} without a program part; {} unreadable graphics entries not compared",
                    c.without_hash, c.without_program, c.unreadable_graphics
                );
                for (kind, n, matched, elsewhere) in &c.by_kind {
                    println!(
                        "kind {kind:>2}: {n:>6} containers, {matched:>6} named by a stage's source hash, of the {} others {elsewhere} have the hash elsewhere in a meta",
                        n - matched
                    );
                }
                for (name, n) in &c.unmatched_names {
                    println!("unmatched {name}: {n}");
                }
                for (dir, (readable, naming, used)) in journals.iter().zip(&c.journals) {
                    println!(
                        "{}: {readable} programs recorded outside the archive with readable shader hashes, {naming} of them name an unmatched container, {used} uses of those",
                        dir.display()
                    );
                }
            }
            Err(e) => eprintln!("containers: {e}"),
        }
    }
    for dir in args {
        match pengvin_gpu::d3d12x::precompile::outside_programs(game.as_ref(), dir.as_ref()) {
            Ok(p) => println!(
                "{}: the outside uses as programs: {p:?}",
                dir.to_string_lossy()
            ),
            Err(e) => eprintln!("{}: {e}", dir.to_string_lossy()),
        }
        match pengvin_gpu::d3d12x::precompile::first_use_census(game.as_ref(), dir.as_ref()) {
            Ok(c) => {
                let uses: usize = c.uses.iter().sum();
                let none: usize = c.unknown.iter().sum();
                let elsewhere =
                    c.in_origins[0] + c.in_origins[1] + c.in_origins[3] + c.in_origins[4];
                let chain_elsewhere = c.in_origins[2] - c.derived_from_archive;
                let out = none + elsewhere + chain_elsewhere;
                outside += out;
                println!(
                    "{}: {uses} uses, {out} outside the set (no origin {none}, origins only in the journal: native {}, stream {}, plain graphics {}, plain compute {}; derived chains ending elsewhere {chain_elsewhere}); inside, a compute source with no root {}",
                    dir.to_string_lossy(),
                    c.in_origins[0],
                    c.in_origins[1],
                    c.in_origins[3],
                    c.in_origins[4],
                    c.compute_without_root.iter().sum::<usize>()
                );
            }
            Err(e) => {
                eprintln!("{}: {e}", dir.to_string_lossy());
                outside += 1;
            }
        }
    }
    std::process::exit(i32::from(outside != 0));
}
