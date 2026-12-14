fn main() {
    let mut args = std::env::args_os().skip(1);
    let (Some(game), Some(out)) = (args.next(), args.next()) else {
        eprintln!("usage: first_use_merge GAME_DIR OUT_DIR JOURNAL_DIR...");
        std::process::exit(2);
    };
    let inputs: Vec<std::path::PathBuf> = args.map(Into::into).collect();
    if inputs.is_empty() {
        eprintln!("usage: first_use_merge GAME_DIR OUT_DIR JOURNAL_DIR...");
        std::process::exit(2);
    }
    let paths: Vec<&std::path::Path> = inputs.iter().map(|p| p.as_path()).collect();
    let counts = match pengvin_gpu::d3d12x::precompile::first_use_merge(game.as_ref(), out.as_ref(), &paths) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let mut kept = 0;
    for (dir, c) in inputs.iter().zip(&counts) {
        kept += c.kept;
        println!(
            "{}: uses {}, kept {}, already there {}, title code (left out) {}, unresolved (left out) {}; origins added {}, roots added {}",
            dir.display(),
            c.uses,
            c.kept,
            c.same,
            c.title_code,
            c.unresolved,
            c.origins_added,
            c.roots_added
        );
    }
    println!("{}: {kept} uses", std::path::Path::new(&out).display());
}
