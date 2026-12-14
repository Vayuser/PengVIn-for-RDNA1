fn main() {
    let mut args = std::env::args_os().skip(1);
    let (Some(game), Some(journal)) = (args.next(), args.next()) else {
        eprintln!("usage: first_use_census GAME_DIR JOURNAL_DIR");
        std::process::exit(2);
    };
    let c = match pengvin_gpu::d3d12x::precompile::first_use_census(game.as_ref(), journal.as_ref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let row = |name: &str, v: [usize; 3]| println!("{name}: graphics {}, compute {}, counted {}", v[0], v[1], v[2]);
    println!("shaders.rpf: {} graphics, {} compute entries", c.graphics_entries, c.compute_entries);
    row("uses", c.uses);
    row("from the archive", c.from_archive);
    row("compute source without a root", c.compute_without_root);
    println!(
        "only in origins.bin: native {}, stream {}, derived {}, plain graphics {}, plain compute {}",
        c.in_origins[0], c.in_origins[1], c.in_origins[2], c.in_origins[3], c.in_origins[4]
    );
    println!(
        "of the derived, with a chain of bases that ends in the archive: {} of {}",
        c.derived_from_archive, c.in_origins[2]
    );
    row("in neither (dropped)", c.unknown);
    let depth: Vec<String> = c.depth_formats.iter().map(|(format, n)| format!("{format}: {n}")).collect();
    println!("depth-stencil formats of the graphics uses (Vulkan value: count): {}", depth.join(", "));
    println!(
        "derived uses left unresolved on purpose (a base that is a stream or plain origin, or not in the folder): {}",
        c.in_origins[2] - c.derived_from_archive
    );
    if c.recorded_without_d16_s8 {
        println!(
            "NOT A JOURNAL TO SHIP: no record names D16_UNORM_S8_UINT (128), so it was recorded on a host without it; \
             its 16-bit depth-stencil uses are folded into 130 and cannot be read back for a host that has the format"
        );
    }
}
