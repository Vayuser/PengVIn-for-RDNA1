//! Measure a compute module from `translation_dump --target nvidia`. Requires `spirv-val`.
//!
//! __GL_SHADER_DISK_CACHE=0 cargo run -p pengvin-gpu --example measure_object -- compute-42-12345.spv

use std::io::Write;
use std::process::{Command, Stdio};

use pengvin_core::paths::Place;
use pengvin_gpu::settings::{self, Settings};

fn read_compute() -> Result<Vec<u32>, String> {
    let mut args = std::env::args_os().skip(1);
    let (Some(path), None) = (args.next(), args.next()) else {
        return Err("usage: measure_object COMPUTE.spv".into());
    };
    let bytes = std::fs::read(&path).map_err(|e| format!("{path:?}: {e}"))?;
    if !bytes.len().is_multiple_of(4) || !bytes.starts_with(&0x0723_0203u32.to_le_bytes()) {
        return Err(format!("{path:?}: expected little-endian SPIR-V words"));
    }
    let mut validator = Command::new("spirv-val")
        .args(["--target-env", "vulkan1.3", "-"])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spirv-val: {e}"))?;
    let written = validator.stdin.take().unwrap().write_all(&bytes);
    if !validator.wait().map_err(|e| e.to_string())?.success() {
        return Err(format!("{path:?}: SPIR-V validation failed"));
    }
    written.map_err(|e| e.to_string())?;

    let words: Vec<_> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect();
    let mut instructions = &words[5..];
    while let Some(&op) = instructions.first() {
        // spirv-val already checked every instruction's word count is non-zero.
        let (instruction, rest) = instructions.split_at((op >> 16) as usize);
        // OpEntryPoint GLCompute %id "main"
        if op & 0xffff == 15
            && matches!(instruction, [_, 5, _, name, 0, ..] if name.to_le_bytes() == *b"main")
        {
            return Ok(words);
        }
        instructions = rest;
    }
    Err(format!(
        "{path:?}: expected a compute entry point named main"
    ))
}

fn run() -> Result<(), String> {
    let words = read_compute()?;
    // The indexed descriptor backend opens its literal sampler file during initialization.
    let private = tempfile::tempdir().map_err(|e| format!("temporary cache: {e}"))?;
    settings::install(Settings {
        cache: Place::new(private.path()),
        ..Settings::for_tools()
    });
    pengvin_gpu::d3d12x::measure_compute_object(&words)
}

fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
