fn main() {
    let usage = || -> ! {
        eprintln!("usage: export_containers GAME_DIR OUT_DIR [--compute K[,K...]] [--graphics K[,K...]]");
        std::process::exit(2);
    };
    let mut args = std::env::args_os().skip(1);
    let (Some(game), Some(out)) = (args.next(), args.next()) else {
        usage()
    };
    let (mut compute, mut graphics) = (Vec::new(), Vec::new());
    while let Some(flag) = args.next() {
        let Some(value) = args.next().and_then(|v| v.into_string().ok()) else {
            usage()
        };
        let target = match flag.to_str() {
            Some("--compute") => &mut compute,
            Some("--graphics") => &mut graphics,
            _ => usage(),
        };
        for item in value.split(',') {
            let Ok(k) = item.trim().parse::<usize>() else {
                usage()
            };
            target.push(k);
        }
    }
    if compute.is_empty() && graphics.is_empty() {
        usage();
    }
    let rows = match pengvin_gpu::d3d12x::precompile::export_containers(
        game.as_ref(),
        out.as_ref(),
        &compute,
        &graphics,
    ) {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let mut missing = false;
    for (label, file) in rows {
        match file {
            Some(file) => println!("{label}: {file}"),
            None => {
                eprintln!("{label}: container not found in shaders.rpf");
                missing = true;
            }
        }
    }
    if missing {
        std::process::exit(1);
    }
}
