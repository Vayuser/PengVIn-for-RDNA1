fn main() {
    let mut args = std::env::args_os().skip(1);
    let (Some(game), Some(out)) = (args.next(), args.next()) else {
        eprintln!("usage: export_shipped GAME_DIR OUT_DIR");
        std::process::exit(2);
    };
    match pengvin_gpu::d3d12x::precompile::export_corpus(game.as_ref(), out.as_ref()) {
        Ok((graphics, compute, other)) => {
            println!("{graphics} graphics, {compute} compute exported; {other} left out (hull/domain/geometry stages or broken entries)");
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
