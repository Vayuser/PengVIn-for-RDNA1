use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};
use pengvin_shader::{
    Container, FourCC, gfx10,
    native::{HwStage, lane_mask_width, native_programs},
};

#[derive(Default)]
struct Census {
    containers: usize,
    stages: BTreeMap<(HwStage, u32, &'static str), usize>,
    code: HashSet<(HwStage, Vec<u8>)>,
    masks: BTreeMap<(HwStage, u32), usize>,
    failures: usize,
}

impl Census {
    fn count(&mut self, name: &str, container: Container<'_>) -> Result<(), String> {
        let dxil = container.part(FourCC(*b"DXIL")).ok_or("no DXIL part")?;
        let programs = native_programs(dxil.data).map_err(|why| why.to_string())?;
        if programs.is_empty() {
            return Err("no native programs".into());
        }
        for program in programs {
            let wave_size = if program.wave64 { 64 } else { 32 };
            let evidence = match gfx10::decode(&program.code) {
                Ok(instructions) => {
                    let (mut wave32, mut wave64) = (false, false);
                    for width in instructions.iter().filter_map(lane_mask_width) {
                        wave32 |= width == 32;
                        wave64 |= width == 64;
                        *self.masks.entry((program.stage, width)).or_default() += 1;
                    }
                    match (wave32, wave64) {
                        (false, false) => "neither",
                        (true, false) => "32",
                        (false, true) => "64",
                        (true, true) => "both",
                    }
                }
                Err(why) => {
                    eprintln!("{name} {:?}: {why}", program.stage);
                    self.failures += 1;
                    "decode failed"
                }
            };
            *self
                .stages
                .entry((program.stage, wave_size, evidence))
                .or_default() += 1;
            self.code.insert((program.stage, program.code));
        }
        Ok(())
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let (Some(game), Some(prefix), None) = (args.next(), args.next(), args.next()) else {
        return Err("usage: shipped_waves GAME_DIR ENTRY_PREFIX".into());
    };
    let prefix = prefix.to_str().ok_or("entry prefix is not UTF-8")?;
    let mut census = Census::default();
    pengvin_gpu::d3d12x::precompile::visit_shipped_shaders(
        Path::new(&game),
        prefix,
        |name, container| {
            census.containers += 1;
            if let Err(why) = container.and_then(|container| census.count(name, container)) {
                eprintln!("{name}: {why}");
                census.failures += 1;
            }
        },
    )?;
    if census.containers == 0 {
        return Err(format!("no entry names start with {prefix:?}"));
    }
    println!("{} containers", census.containers);
    println!("stage\tmetadata wave\tlane-mask evidence\tprograms");
    for ((stage, wave_size, evidence), count) in census.stages {
        println!("{stage:?}\t{wave_size}\t{evidence}\t{count}");
    }
    let mut unique = BTreeMap::<_, usize>::new();
    for (stage, _) in census.code {
        *unique.entry(stage).or_default() += 1;
    }
    for (stage, count) in unique {
        println!("{stage:?}: {count} distinct instruction streams");
    }
    for ((stage, width), count) in census.masks {
        println!("{stage:?}: {count} wave{width} lane-mask instructions");
    }
    if census.failures != 0 {
        return Err(format!(
            "{} containers or programs could not be read",
            census.failures
        ));
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            std::process::ExitCode::FAILURE
        }
    }
}
