use std::io::{self, Write};
use std::path::Path;

use pengvin_shader::gfx10::exec::Program;
use pengvin_shader::harness::corpus;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Err(error) = run(&args, io::stdout().lock()) {
        eprintln!("listing: {error}");
        std::process::exit(2);
    }
}

fn run(args: &[&str], out: impl Write) -> Result<(), String> {
    if args.is_empty() || args.len() > 4 {
        return Err("usage: listing PSO_DIR [STAGE] [OFFSET_HEX] [RADIUS]".into());
    }
    let dir = Path::new(args[0]);
    if !dir.is_dir() {
        return Err(format!("{} is not a PSO directory", dir.display()));
    }
    list(corpus::stages(dir), &args[1..], out)
}

fn list(stages: Vec<corpus::Stage>, args: &[&str], mut out: impl Write) -> Result<(), String> {
    let label = args.first().copied();
    let at = args.get(1).map(|&s| {
        let digits = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
        usize::from_str_radix(digits, 16).map_err(|e| format!("invalid hex offset {s:?}: {e}"))
    }).transpose()?;
    let radius = args.get(2).map(|&s| s.parse::<usize>().map_err(|e| format!("invalid radius {s:?}: {e}"))).transpose()?.unwrap_or(30);
    let mut stages = stages.into_iter().filter(|stage| label.is_none_or(|label| label == stage.label)).peekable();
    if stages.peek().is_none() {
        return Err(label.map_or_else(|| "no stages in the PSO directory".into(), |label| format!("stage {label:?} is absent from the PSO")));
    }
    for stage in stages {
        let program = Program::new(&stage.code, stage.options.wave64).map(|p| p.starting(stage.options.float_mode)).map_err(|e| format!("{}/{}: {e}", stage.pso, stage.label))?;
        let range = match at {
            Some(offset) => {
                let k = program.index(offset).ok_or_else(|| format!("offset {offset:#x} is not an instruction in {}/{}", stage.pso, stage.label))?;
                k.saturating_sub(radius)..k.saturating_add(radius / 3).saturating_add(1).min(program.insts.len())
            }
            None => 0..program.insts.len(),
        };
        writeln!(out, "== {} {} wave64={} insts={}", stage.pso, stage.label, stage.options.wave64, program.insts.len()).map_err(|e| e.to_string())?;
        for k in range {
            let i = &program.insts[k];
            let words: Vec<String> = i.words.iter().map(|w| format!("{w:08x}")).collect();
            writeln!(out, "  {:#06x} {:<60} {}", i.offset, i.text(stage.options.wave64), words.join(" ")).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage() -> Vec<corpus::Stage> {
        vec![corpus::Stage {
            pso: "218_test".into(),
            label: "cs",
            code: 0xbf81_0000u32.to_le_bytes().to_vec(),
            options: Default::default(),
        }]
    }
}
