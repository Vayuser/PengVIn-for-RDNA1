//! Programs edited at random from one body, merged and translated as one: each program, run as
//! its variant of the merge, computes what the GFX10 interpreter computes for it alone. An edit
//! may give one program a branch, a jump or an end of its own.

use std::collections::HashMap;

use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
use crate::harness::asm::{Arg, Mods, assemble, program};
use crate::merge::merge;

use super::super::merged::keeps_facts;
use super::super::{ShaderOptions, ShaderStage, VARIANT, translate_gfx10_to_spirv};
use super::{assert_spirv_valid, eval_spirv_lane0_traced_with_push};

const OUT: u32 = 0x2000_0000;

/// xorshift64*, seeded per case so a failure names the seed that gives it.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n.max(1)
    }

    fn word(&mut self) -> u32 {
        (self.below(1 << 16) as u32) << 16 | self.below(1 << 16) as u32
    }
}

fn asm(name: &str, dst: Arg, src: &[Arg]) -> Vec<u32> {
    assemble(name, Some(dst), src, Mods::default()).unwrap_or_else(|| panic!("{name}"))
}

/// A piece of a body: instructions, or a jump forward over the next few pieces.
#[derive(Clone)]
enum Item {
    Op(Vec<u32>),
    /// `s_branch`, `s_cbranch_scc0` or `s_cbranch_scc1` (its SOPP opcode) over this many pieces.
    Skip(u32, usize),
    /// `v8` folds `v1`-`v5`, is stored, and the program ends.
    End,
}

impl Item {
    fn words(&self, after: &[Item]) -> Vec<u32> {
        match self {
            Item::Op(words) => words.clone(),
            Item::Skip(op, over) => {
                let dwords: usize = after.iter().take(*over).enumerate().map(|(k, i)| i.words(&after[k + 1..]).len()).sum();
                vec![0xBF80_0000 | op << 16 | dwords as u32]
            }
            Item::End => [fold(), vec![0xDC70_8000, 0x007D_080A, 0xBF81_0000]].concat(),
        }
    }
}

fn render(items: &[Item]) -> Vec<u32> {
    items.iter().enumerate().flat_map(|(k, i)| i.words(&items[k + 1..])).collect()
}

/// `v8` folds `v1`-`v5`.
fn fold() -> Vec<u32> {
    let mut words = asm("v_mov_b32", Arg::V(8), &[Arg::V(1)]);
    for (op, r) in [("v_add_nc_u32", 2), ("v_xor_b32", 3), ("v_add_nc_u32", 4), ("v_xor_b32", 5)] {
        words.extend(asm(op, Arg::V(8), &[Arg::V(r), Arg::V(8)]));
    }
    words
}

/// One piece: mostly an instruction over `v1`-`v5` and `s10`-`s13`, sometimes a comparison, a
/// jump forward or an end.
fn item(rng: &mut Rng) -> Item {
    match rng.below(8) {
        0 | 1 => Item::Skip([0x02, 0x04, 0x05][rng.below(3)], 1 + rng.below(3)),
        2 => Item::Op(vec![0xBF07_0000 | (10 + rng.below(4) as u32) << 8 | (10 + rng.below(4) as u32)]), // s_cmp_lg_u32
        3 => Item::End,
        _ => Item::Op(instruction(rng)),
    }
}

/// One instruction over `v1`-`v5` and `s10`-`s13`.
fn instruction(rng: &mut Rng) -> Vec<u32> {
    const VALU: [&str; 9] = [
        "v_add_nc_u32",
        "v_sub_nc_u32",
        "v_and_b32",
        "v_or_b32",
        "v_xor_b32",
        "v_max_u32",
        "v_min_u32",
        "v_lshlrev_b32",
        "v_mul_u32_u24",
    ];
    let v = |rng: &mut Rng| Arg::V(1 + rng.below(5) as u8);
    let s = |rng: &mut Rng| Arg::S(10 + rng.below(4) as u8);
    match rng.below(12) {
        k @ 0..9 => {
            let (dst, a) = (v(rng), if rng.below(4) == 0 { s(rng) } else { v(rng) });
            asm(VALU[k], dst, &[a, v(rng)])
        }
        9 => asm("v_mov_b32", v(rng), &[s(rng)]),
        10 => asm("s_add_u32", s(rng), &[s(rng), s(rng)]),
        _ => asm("s_mov_b32", s(rng), &[Arg::Lit(rng.word())]),
    }
}

/// A few pieces inserted, deleted or replaced.
fn edited(body: &[Item], rng: &mut Rng) -> Vec<Item> {
    let mut out = body.to_vec();
    for _ in 0..1 + rng.below(2) {
        let at = rng.below(out.len() + 1);
        match rng.below(3) {
            0 => out.insert(at, item(rng)),
            1 if at < out.len() && out.len() > 1 => {
                out.remove(at);
            }
            _ if at < out.len() => out[at] = item(rng),
            _ => out.insert(at, item(rng)),
        }
    }
    out
}

/// `v[10:11]` = OUT and `v1`-`v5`, `s10`-`s13` given; `head`; a shared `s_cmp_lt_u32 s10, s11;
/// s_cbranch_scc1` over `tail`; then `v8` folds `v1`-`v5` and is stored.
fn whole(inputs: &[Vec<u32>], head: &[Item], tail: &[Item]) -> Vec<u8> {
    let tail = render(tail);
    let mut words = asm("v_mov_b32", Arg::V(10), &[Arg::Lit(OUT)]);
    words.extend(asm("v_mov_b32", Arg::V(11), &[Arg::Lit(0)]));
    words.extend(inputs.concat());
    words.extend(render(head));
    words.push(0xBF0A_0B0A); // s_cmp_lt_u32 s10, s11
    words.push(0xBF85_0000 | tail.len() as u32);
    words.extend(tail);
    words.extend(Item::End.words(&[])); // global_store_dword v[10:11], v8, off; s_endpgm
    program(&[words])
}

fn interpreted(code: &[u8]) -> u32 {
    struct Nothing;
    impl Host for Nothing {
        fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
            false
        }
        fn writable(&mut self, _: u64, _: usize) -> bool {
            true
        }
    }
    let code = Program::new(code, false).unwrap();
    let mut wave = Wave::new(0);
    wave.s[usize::from(EXEC)] = u32::MAX;
    let mut host = Nothing;
    let mut machine = Machine::new(&code, wave, &mut host);
    machine.run().unwrap();
    machine.wave.v[8][0]
}

#[test]
fn programs_edited_at_random_and_merged_each_compute_what_they_do_alone() {
    each_seed_computes_what_its_programs_do_alone(16);
}

#[test]
#[ignore = "slow: 1,000 seeds take about 12 s in a debug build"]
fn programs_edited_at_random_and_merged_each_compute_what_they_do_alone_over_many_seeds() {
    each_seed_computes_what_its_programs_do_alone(1000);
}

fn each_seed_computes_what_its_programs_do_alone(seeds: u64) {
    let names: Vec<_> = crate::gfx10::decode(&whole(&[], &[], &[])).unwrap().iter().filter_map(|i| i.name().map(str::to_owned)).collect();
    assert!(names.iter().any(|n| n == "s_cmp_lt_u32") && names.iter().any(|n| n == "s_cbranch_scc1"), "{names:?}");
    let mut kept = 0;
    for seed in 1..=seeds {
        // Arrange: 2 to 4 programs, each a few edits from one body.
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let head: Vec<Item> = (0..3 + rng.below(6)).map(|_| item(&mut rng)).collect();
        let tail: Vec<Item> = (0..2 + rng.below(5)).map(|_| item(&mut rng)).collect();
        let mut shared: Vec<Vec<u32>> = (1..=5u8).map(|r| asm("v_mov_b32", Arg::V(r), &[Arg::Lit(rng.word())])).collect();
        for r in 12..=13u8 {
            shared.push(asm("s_mov_b32", Arg::S(r), &[Arg::Lit(rng.word())]));
        }
        let codes: Vec<Vec<u8>> = (0..2 + rng.below(3))
            .map(|_| {
                // s10 and s11, which the shared branch compares, are each program's own.
                let mut inputs = shared.clone();
                for r in 10..=11u8 {
                    inputs.push(asm("s_mov_b32", Arg::S(r), &[Arg::Lit(rng.word() % 4)]));
                }
                whole(&inputs, &edited(&head, &mut rng), &edited(&tail, &mut rng))
            })
            .collect();
        let programs: Vec<&[u8]> = codes.iter().map(Vec::as_slice).collect();
        let Ok(merged) = merge(&programs) else { continue };
        let options = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            variants: Some(merged.variants.clone()),
            ..ShaderOptions::default()
        };
        if keeps_facts(&programs, &merged, &options).is_err() {
            continue;
        }
        kept += 1;

        // Act
        let words = translate_gfx10_to_spirv(&merged.code, &options).unwrap_or_else(|e| panic!("seed {seed}: {e}")).words;

        // Assert
        if seed % 20 == 0 {
            assert_spirv_valid(&words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>());
        }
        for (v, code) in codes.iter().enumerate() {
            let mut push = [0u32; 64];
            push[VARIANT as usize] = v as u32;
            let mut mem = HashMap::from([(u64::from(OUT), 0xdead_beef)]);
            eval_spirv_lane0_traced_with_push(&words, &push, &mut mem);
            assert_eq!(mem[&u64::from(OUT)], interpreted(code), "seed {seed}: program {v}");
        }
    }
    assert!(kept >= seeds / 2, "only {kept} of {seeds} merges were kept");
}

