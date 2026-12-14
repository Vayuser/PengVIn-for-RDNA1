fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let Some(game) = args.next() else {
        eprintln!("usage: stages_set GAME_DIR [JOURNAL_DIR...]");
        std::process::exit(2);
    };
    let set = pengvin_gpu::d3d12x::precompile::stage_set(game.as_ref()).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    println!(
        "the stage set: {} stages = {} the entries name + {} archive containers no entry names + {} only in the binaries",
        set.stages.len(),
        set.entry_stages,
        set.unpaired_containers,
        set.embedded_only
    );
    println!(
        "containers found: {} in shaders.rpf, {} in the binaries; entry stages the container walk does not find: {}",
        set.archive_containers, set.embedded_containers, set.entry_stages_without_container
    );
    println!(
        "entries: {} unreadable, {} incomplete; program keys shared by several entries: {} ({} with different stages); containers of shaders.rpf: {} broken, {} without a hash",
        set.unreadable_entries,
        set.incomplete_entries,
        set.shared_sources,
        set.shared_sources_differing,
        set.broken_containers,
        set.unhashed_containers
    );
    println!("hash {}", hex(&set.hash));
    let mut proven = true;
    for dir in args {
        let o = pengvin_gpu::d3d12x::precompile::outside_stages(&set, dir.as_ref());
        proven &= o.proven();
        for fault in &o.journal_faults {
            println!("{}: not read whole: {fault}", dir.to_string_lossy());
        }
        println!(
            "{}: {} uses: {} from archive programs, {} from title-code programs, {} from native programs in no entry, {} archive uses with an incomplete entry, {} unresolved (no stage to read), {} title-code uses with a shader without a source hash",
            dir.to_string_lossy(),
            o.uses,
            o.archive_uses,
            o.title_code_uses,
            o.native_uses,
            o.incomplete_archive_uses,
            o.unresolved_uses,
            o.unhashed_shader_uses
        );
        if o.unresolved_uses != 0 {
            println!(
                "{}: unresolved: {} with no origin, {} ending in {} ids that no entry or record has{}, {} with a record without a shader",
                dir.to_string_lossy(),
                o.no_origin_uses,
                o.unknown_origin_uses,
                o.unknown_origins,
                o.unknown_listed.iter().map(|h| format!(" {}", hex(h))).collect::<String>(),
                o.unresolved_uses - o.no_origin_uses - o.unknown_origin_uses
            );
        }
        println!(
            "{}: {} compute programs in native-roots.bin, {} of them in no entry: {} with no shader recorded{}, {} recorded shaders outside the set{}",
            dir.to_string_lossy(),
            o.roots,
            o.roots_outside,
            o.roots_unrecorded,
            o.roots_listed.iter().map(|h| format!(" {}", hex(h))).collect::<String>(),
            o.root_stages_outside,
            o.root_stages_listed.iter().map(|h| format!(" {}", hex(h))).collect::<String>()
        );
        println!(
            "{}: {} distinct stages ({} from archive programs, {} from title-code and native programs), {} outside the set ({} title-code, {} archive){}; archive stages in no container: {}",
            dir.to_string_lossy(),
            o.stages,
            o.archive_stages,
            o.title_code_stages,
            o.outside_stages,
            o.title_code_outside,
            o.archive_outside,
            o.outside_listed.iter().map(|h| format!(" {}", hex(h))).collect::<String>(),
            o.archive_stages_without_container
        );
    }
    std::process::exit(i32::from(!proven));
}
