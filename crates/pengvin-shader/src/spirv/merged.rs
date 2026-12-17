//! Merged programs ([`crate::merge`]) translate as one, and some facts the translator works out
//! per instruction follow the code's paths. Where two programs' paths meet, a fact each holds on
//! its own may be lost or changed. A merge is only used when every such fact of every program is
//! the same in the merged program.

use std::collections::HashMap;

use super::{ShaderOptions, SpirvError, cfg::Cfg};
use crate::gfx10;
use crate::merge::Merged;

/// Per instruction offset, the facts that change what it does when lost.
#[derive(Debug, PartialEq)]
struct Facts {
    sampler: Option<[u32; 4]>,
    literal_sampler: bool,
    rounds: Option<super::rounding::Rounds>,
    buffer_modes: Option<super::buffer_modes::KnownModes>,
    table_cbv: (bool, bool),
}

struct Analysis {
    host_rtz: bool,
    quads: bool,
    samplers: HashMap<usize, [u32; 4]>,
    literal: std::collections::HashSet<usize>,
    rounds: HashMap<usize, super::rounding::Rounds>,
    buffer_modes: HashMap<usize, super::buffer_modes::KnownModes>,
    table_cbv: super::table_cbv::TableCbvPlan,
}

impl Analysis {
    fn of(cfg: &Cfg, opts: &ShaderOptions) -> Self {
        let (host_rtz, rounds) = super::rounding::execution(cfg, opts.float_mode, opts.target.rounds_halves_toward_zero);
        Self {
            host_rtz,
            quads: super::execflow::derives_from_quads(cfg),
            samplers: super::execflow::eval_literal_samplers(cfg, opts.wave64),
            literal: super::execflow::literal_samplers(cfg, opts.wave64),
            rounds,
            buffer_modes: super::buffer_modes::analyze(cfg, opts.wave64),
            table_cbv: super::table_cbv::analyze(cfg, opts, 0),
        }
    }

    fn at(&self, offset: usize) -> Facts {
        Facts {
            sampler: self.samplers.get(&offset).copied(),
            literal_sampler: self.literal.contains(&offset),
            rounds: self.rounds.get(&offset).copied(),
            buffer_modes: self.buffer_modes.get(&offset).copied(),
            table_cbv: (self.table_cbv.desc_loads.contains_key(&offset), self.table_cbv.buffer_loads.contains_key(&offset)),
        }
    }
}

/// Refuses `merged` unless each of `programs`, translated alone with `options`, has the same
/// facts at each of its instructions as the merged program has there.
pub fn keeps_facts(programs: &[&[u8]], merged: &Merged, options: &ShaderOptions) -> Result<(), SpirvError> {
    let alone = ShaderOptions { variants: None, ..options.clone() };
    let with = ShaderOptions { variants: Some(merged.variants.clone()), ..options.clone() };
    let whole = Analysis::of(&super::lifted(&merged.code, &with)?.0, &with);
    let insts = gfx10::decode(&merged.code).map_err(|e| SpirvError::Lowering(format!("{e}")))?;
    for (v, code) in programs.iter().enumerate() {
        let own = Analysis::of(&super::lifted(code, &alone)?.0, &alone);
        if own.host_rtz != whole.host_rtz {
            return Err(SpirvError::Lowering(format!("merged, program {v} would round halves differently")));
        }
        if own.quads != whole.quads {
            return Err(SpirvError::Lowering(format!("merged, program {v} would take derivatives from quads differently")));
        }
        let list = gfx10::decode(code).map_err(|e| SpirvError::Lowering(format!("{e}")))?;
        let mine = insts.iter().filter(|i| merged.variants.mask(i.offset).is_none_or(|m| m & 1 << v != 0));
        for (want, got) in list.iter().zip(mine) {
            let (a, b) = (own.at(want.offset), whole.at(got.offset));
            if a != b {
                return Err(SpirvError::Lowering(format!(
                    "merged, program {v}'s {} would lose what it knows there ({a:?}, merged {b:?})",
                    want.text(false)
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShaderStage;
    use crate::harness::asm::{Arg, Mods, assemble, program};
    use crate::merge::merge;

    const ROUND_TOWARD_ZERO: u32 = 0xBFA4_000C;
    /// `image_sample_lz v[4:7], v0, s[0:7], s[8:11]`.
    const IMAGE_SAMPLE_LZ_S8: u32 = 0xF09C_0F00;
    const IMAGE_SAMPLE_LZ_S8_WORD1: u32 = 0x0040_0400;
    /// `image_sample v[4:7], v0, s[0:7], s[8:11]`: its level of detail comes from the quad.
    const IMAGE_SAMPLE_S8: u32 = 0xF080_0F00;

    fn compute() -> ShaderOptions {
        ShaderOptions { stage: ShaderStage::Compute, wave64: false, ..ShaderOptions::default() }
    }

    #[test]
    fn a_merge_is_kept_only_where_each_program_keeps_what_the_translator_knows() {
        let add = assemble("v_add_f16", Some(Arg::V(1)), &[Arg::V(2), Arg::V(3)], Mods::default()).unwrap();
        let xor = assemble("v_xor_b32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap();
        let add64 = assemble("v_add_f64", Some(Arg::V(2)), &[Arg::V(4), Arg::V(6)], Mods::default()).unwrap();
        let sampler = |w: u32| (8..12).map(|s| assemble("s_mov_b32", Some(Arg::S(s)), &[Arg::Lit(w + u32::from(s))], Mods::default()).unwrap()).collect::<Vec<_>>();
        let sample = vec![IMAGE_SAMPLE_LZ_S8, IMAGE_SAMPLE_LZ_S8_WORD1];
        let quad_sample = vec![IMAGE_SAMPLE_S8, IMAGE_SAMPLE_LZ_S8_WORD1];
        assert_eq!(gfx10::decode(&program(std::slice::from_ref(&quad_sample))).unwrap()[0].name(), Some("image_sample"));
        type Case<'a> = (&'a str, Vec<Vec<u32>>, Vec<Vec<u32>>, bool);
        let cases: [Case<'_>; 6] = [
            ("an instruction of one program that changes no fact", vec![xor, add.clone()], vec![add.clone()], true),
            ("round toward zero set by one program before a shared f16 add", vec![vec![ROUND_TOWARD_ZERO], add.clone()], vec![add], false),
            ("round toward zero set by one program before a shared f64 add", vec![vec![ROUND_TOWARD_ZERO], add64.clone()], vec![add64], false),
            ("the same literal sampler in both", [sampler(0x100), vec![sample.clone()]].concat(), [sampler(0x100), vec![sample.clone()]].concat(), true),
            ("a different literal sampler before a shared sample", [sampler(0x100), vec![sample.clone()]].concat(), [sampler(0x200), vec![sample.clone()]].concat(), false),
            ("a sample that takes its level of detail from the quad in one program only", [sampler(0x100), vec![sample.clone()]].concat(), [sampler(0x100), vec![quad_sample]].concat(), false),
        ];
        for (what, a, b, kept) in cases {
            // Arrange
            let (a, b) = (program(&a), program(&b));
            let merged = merge(&[&a, &b]).unwrap();

            // Act
            let got = keeps_facts(&[&a, &b], &merged, &compute());

            // Assert
            assert_eq!(got.is_ok(), kept, "{what}: {got:?}");
        }
    }

    #[test]
    fn a_merged_program_translates_to_valid_spirv() {
        // Arrange
        let xor = assemble("v_xor_b32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap();
        let add = assemble("v_add_nc_u32", Some(Arg::V(1)), &[Arg::V(2), Arg::V(3)], Mods::default()).unwrap();
        let merged = merge(&[&program(&[xor, add.clone()]), &program(&[add])]).unwrap();
        let options = ShaderOptions { variants: Some(merged.variants.clone()), ..compute() };

        // Act
        let words = crate::translate_gfx10_to_spirv(&merged.code, &options).unwrap().words;

        // Assert
        let Ok(mut child) = std::process::Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        else {
            panic!("spirv-val is not on the path");
        };
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), &bytes).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
}
