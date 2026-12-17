//! Merged programs whose control flow differs: each program, run as its variant of the merge,
//! computes what it computes alone.

use std::collections::HashMap;

use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
use crate::harness::asm::program;
use crate::merge::merge;

use super::super::{ShaderOptions, ShaderStage, VARIANT, translate_gfx10_to_spirv};
use super::{assert_spirv_valid, eval_spirv_lane0_traced_with_push};

const OUT: u32 = 0x2000_0000;

/// `v_add_nc_u32 v8, k, v8` with `k` an inline integer.
fn add(k: u32) -> Vec<u32> {
    vec![0x4A10_1080 | k]
}

/// `s_cmp_eq_u32 s0, k`.
fn s0_is(k: u32) -> Vec<u32> {
    vec![0xBF06_8000 | k << 8]
}

fn sopp(op: u32, dwords: i16) -> Vec<u32> {
    vec![0xBF80_0000 | op << 16 | u32::from(dwords as u16)]
}

/// `s_branch` over `dwords`.
fn jump(dwords: i16) -> Vec<u32> {
    sopp(0x02, dwords)
}

/// `s_cbranch_scc1` over `dwords`.
fn if_scc(dwords: i16) -> Vec<u32> {
    sopp(0x05, dwords)
}

/// `s_cbranch_scc0` over `dwords`.
fn unless_scc(dwords: i16) -> Vec<u32> {
    sopp(0x04, dwords)
}

/// `global_store_dword v[0:1], v8, off`: every end of a program stores what it has.
fn store() -> Vec<u32> {
    vec![0xDC70_8000, 0x007D_0800]
}

fn end() -> Vec<u32> {
    vec![0xBF81_0000]
}

/// `v[0:1]` = OUT, `v8` = 0.
fn start() -> Vec<Vec<u32>> {
    vec![vec![0x7E00_02FF, OUT], vec![0x7E02_0280], vec![0x7E10_0280]]
}

/// `s1` = 3, then a body that adds 1 and counts `s1` down: the back edge is the caller's.
fn counted() -> Vec<Vec<u32>> {
    vec![
        vec![0xBE81_0383],
        add(1),
        vec![0x8081_8101], // s_sub_u32 s1, s1, 1
        vec![0xBF07_8001], // s_cmp_lg_u32 s1, 0
    ]
}

fn whole(body: Vec<Vec<u32>>) -> Vec<u8> {
    program(&[start(), body, vec![store(), end()]].concat())
}

fn interpreted(code: &[u8], s0: u32) -> u32 {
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
    wave.s[0] = s0;
    let mut host = Nothing;
    let mut machine = Machine::new(&code, wave, &mut host);
    machine.run().unwrap();
    machine.wave.v[8][0]
}

#[test]
fn each_program_of_a_merge_with_flow_of_its_own_computes_what_it_does_alone() {
    let cases: [(&str, Vec<Vec<Vec<u32>>>); 8] = [
        ("a branch one program has", vec![
            vec![s0_is(1), if_scc(1), add(1), add(2)],
            vec![s0_is(1), add(1), add(2)],
        ]),
        ("a jump one program has", vec![
            vec![add(4), jump(1), add(1), add(2)],
            vec![add(4), add(1), add(2)],
        ]),
        ("one branch landing in three places", vec![
            vec![s0_is(2), if_scc(1), add(1), add(2), add(3)],
            vec![s0_is(2), if_scc(2), add(1), add(2), add(3)],
            vec![s0_is(2), if_scc(3), add(1), add(2), add(3)],
        ]),
        ("a back edge one program has", vec![
            [counted(), vec![if_scc(-4), add(2)]].concat(),
            [counted(), vec![add(2)]].concat(),
        ]),
        ("an end one program has", vec![
            vec![add(3), s0_is(1), unless_scc(3), store(), end(), add(5)],
            vec![add(3), s0_is(1), add(5)],
        ]),
        ("a branch both have and one more of one program's", vec![
            vec![s0_is(0), if_scc(2), add(1), s0_is(3), if_scc(1), add(2), add(3)],
            vec![s0_is(0), if_scc(2), add(1), s0_is(3), add(2), add(3)],
        ]),
        ("an end one program reaches only by a branch, after a shared jump", vec![
            vec![s0_is(9), if_scc(2), add(1), jump(1), end(), add(2)],
            vec![s0_is(9), add(1), jump(0), add(2)],
        ]),
        ("a jump both have that lands in two places", vec![
            vec![s0_is(1), if_scc(1), jump(1), add(1), add(3), add(2)],
            vec![s0_is(1), if_scc(1), jump(2), add(1), add(3), add(2)],
        ]),
    ];
    for (what, bodies) in cases {
        // Arrange
        let codes: Vec<Vec<u8>> = bodies.into_iter().map(whole).collect();
        let merged = merge(&codes.iter().map(Vec::as_slice).collect::<Vec<_>>()).unwrap_or_else(|e| panic!("{what}: {e}"));
        let options = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            user_sgpr_count: 1,
            variants: Some(merged.variants.clone()),
            ..ShaderOptions::default()
        };

        // Act
        let words = translate_gfx10_to_spirv(&merged.code, &options).unwrap_or_else(|e| panic!("{what}: {e}")).words;

        // Assert
        assert_spirv_valid(&words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>());
        for (v, code) in codes.iter().enumerate() {
            for s0 in 0..4 {
                let mut push = [0u32; 64];
                push[0] = s0;
                push[VARIANT as usize] = v as u32;
                let mut mem = HashMap::from([(u64::from(OUT), 0xdead_beef)]);
                eval_spirv_lane0_traced_with_push(&words, &push, &mut mem);
                assert_eq!(mem[&u64::from(OUT)], interpreted(code, s0), "{what}: program {v} with s0 = {s0}");
            }
        }
    }
}
