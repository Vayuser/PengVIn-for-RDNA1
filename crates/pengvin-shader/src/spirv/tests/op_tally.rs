use crate::harness::asm::{Arg, Mods, assemble};

use super::super::op_tally::{self, Count, FUNCTION, OP, OUTSIDE, Tally};
use super::super::ops::{OP_BRANCH_CONDITIONAL, OP_FUNCTION_CALL, OP_LABEL, OP_SWITCH};
use super::super::{ShaderOptions, ShaderStage, translate_gfx10_to_spirv};
use super::denormals::{nvidia, unvalidated_module};
use super::{S_ENDPGM, spirv_insts, words_to_bytes};

fn a(name: &str, dst: Option<Arg>, src: &[Arg]) -> Vec<u32> {
    assemble(name, dst, src, Mods::default()).unwrap_or_else(|| panic!("assemble {name}"))
}

fn fma(dst: u8, first: u8) -> Vec<u32> {
    a("v_fma_f32", Some(Arg::V(dst)), &[Arg::V(first), Arg::V(first + 1), Arg::V(first + 2)])
}

/// What translating `build` tallies, once with the counting on: the same words as with it off, and every instruction,
/// label, conditional branch or switch, and call in the module counted once.
fn tallied(build: impl Fn() -> Vec<u32>) -> Tally {
    let plain = build();
    op_tally::start();
    let counted = build();
    let tally = op_tally::take();
    assert_eq!(plain, counted, "counting changed the module");
    let insts = spirv_insts(&counted);
    let of = |ops: &[u32]| insts.iter().filter(|&&(op, _)| ops.contains(&op)).count() as u64;
    let total = |field: fn(&Count) -> u64| tally.values().map(field).sum::<u64>();
    assert_eq!(total(|c| c.instructions), insts.len() as u64, "{tally:?}");
    assert_eq!(total(|c| c.blocks), of(&[OP_LABEL]), "{tally:?}");
    assert_eq!(total(|c| c.branches), of(&[OP_BRANCH_CONDITIONAL, OP_SWITCH]), "{tally:?}");
    assert_eq!(total(|c| c.calls), of(&[OP_FUNCTION_CALL]), "{tally:?}");
    tally
}

fn translated(words: &[u32]) -> Vec<u32> {
    let opts = ShaderOptions { stage: ShaderStage::Compute, workgroup_size: [32, 1, 1], ..ShaderOptions::default() };
    translate_gfx10_to_spirv(&words_to_bytes(words), &opts).unwrap().words
}

/// Half the lanes take an EXEC diamond whose arm writes a lane and a scalar register.
fn masked_diamond() -> Vec<u32> {
    let arm = [
        a("v_add_nc_u32", Some(Arg::V(4)), &[Arg::V(0), Arg::V(4)]),
        a("s_add_u32", Some(Arg::S(10)), &[Arg::S(10), Arg::Code(128 + 3)]),
    ]
    .concat();
    let skip = 0xBF88_0000 | arm.len() as u32; // s_cbranch_execz over the arm
    let mut words = [
        a("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(128 + 7)]),
        a("v_cmp_gt_u32", None, &[Arg::Code(128 + 16), Arg::V(0)]),
        a("s_and_saveexec_b32", Some(Arg::S(12)), &[Arg::S(106)]),
        vec![skip],
        arm,
        a("s_or_b32", Some(Arg::S(126)), &[Arg::S(126), Arg::S(12)]),
        a("v_mov_b32", Some(Arg::V(5)), &[Arg::S(10)]),
    ]
    .concat();
    words.push(S_ENDPGM);
    translated(&words)
}

/// Four trips round `s_add_u32 s5, s5, 1; s_cmp_lt_u32 s5, 4; s_cbranch_scc1 back`.
fn counted_loop() -> Vec<u32> {
    let mut words = [
        a("s_add_u32", Some(Arg::S(5)), &[Arg::S(5), Arg::Code(129)]),
        a("s_cmp_lt_u32", None, &[Arg::S(5), Arg::Code(132)]),
    ]
    .concat();
    let back = -(words.len() as i32 + 1);
    words.push(0xBF85_0000 | (back as u16 as u32));
    words.push(S_ENDPGM);
    translated(&words)
}

/// A loop with two ways in, which no structured region holds: the state machine's `OpSwitch` runs it.
/// `s_cmp; s_cbranch_scc1 L2; L1: s_add s5; s_cmp; s_cbranch_scc0 end; L2: s_add s6; s_cmp; s_cbranch_scc1 L1; end:`
fn two_entry_loop() -> Vec<u32> {
    let add = |s: u8| a("s_add_u32", Some(Arg::S(s)), &[Arg::S(s), Arg::Code(129)]);
    let cmp = || a("s_cmp_lt_u32", None, &[Arg::S(5), Arg::Code(132)]);
    let branch = |op: u32, at: i32, to: i32| op | ((to - at - 1) as i16 as u16 as u32);
    let (scc0, scc1) = (0xBF84_0000, 0xBF85_0000);
    let words = [
        cmp(),
        vec![branch(scc1, 1, 5)],
        add(5),
        cmp(),
        vec![branch(scc0, 4, 8)],
        add(6),
        cmp(),
        vec![branch(scc1, 7, 2)],
        vec![S_ENDPGM],
    ]
    .concat();
    assert_eq!(words.len(), 9, "every instruction one word, so the branch offsets hold");
    translated(&words)
}

/// `n` fused multiply-adds of registers the run loads, under NVIDIA's facts: they wait for one FLT_MIN decision.
fn fused_group(n: u8) -> Vec<u32> {
    let mut ops: Vec<Vec<u32>> = [fma(0, 8), fma(20, 11), fma(21, 11)].into_iter().take(n.into()).collect();
    if n >= 2 {
        ops.push(a("v_or_b32", Some(Arg::V(0)), &[Arg::V(0), Arg::V(20)]));
    }
    if n >= 3 {
        ops.push(a("v_or_b32", Some(Arg::V(0)), &[Arg::V(0), Arg::V(21)]));
    }
    unvalidated_module(&[0; 6], 8, &ops, true, nvidia())
}

/// Every key that opens a block, with how many: the rows below are the whole tally's blocks, so a block charged
/// to the wrong construct changes two rows, not just the sum.
fn blocks(tally: &Tally) -> Vec<((&'static str, &'static str), u64)> {
    let mut rows: Vec<_> = tally.iter().filter(|(_, c)| c.blocks > 0).map(|(&key, c)| (key, c.blocks)).collect();
    rows.sort();
    rows
}

#[test]
fn a_block_is_charged_to_the_construct_that_opens_it() {
    type Row = (&'static str, fn() -> Vec<u32>, &'static [((&'static str, &'static str), u64)]);
    // The function's entry label is the one block no construct opens: `(OUTSIDE, OP)` in every row.
    let rows: [Row; 3] = [
        // Empty `if` arms are elided, so `s_cbranch_execz` opens only its non-empty arm and merge (2 blocks).
        ("a divergent EXEC region", masked_diamond, &[((OUTSIDE, OP), 1), ((OUTSIDE, "exec region"), 6), (("s_cbranch_execz", "if"), 2)]),
        // The loop's header, body, continue and merge, apart from the back edge's own branch.
        ("a loop", counted_loop, &[((OUTSIDE, OP), 1), ((OUTSIDE, "loop"), 4), (("s_cbranch_scc1", "if"), 3)]),
        // The decision's `exact` and `done`, then the function's entry; the run's loads and stores open their own.
        (
            "a fused FMA group",
            || fused_group(2),
            &[
                ((FUNCTION, "fused_tiny"), 1),
                ((OUTSIDE, OP), 1),
                ((OUTSIDE, "fused group"), 2),
                (("global_load_dword", OP), 12),
                (("global_store_dword", OP), 2),
            ],
        ),
    ];
    for (what, build, wanted) in rows {
        let tally = tallied(build);
        let mut wanted = wanted.to_vec();
        wanted.sort();
        assert_eq!(blocks(&tally), wanted, "{what}: {tally:?}");
    }
}

#[test]
fn a_fused_group_is_one_branch_and_a_call_per_member() {
    for n in 1..=3 {
        let tally = tallied(|| fused_group(n));
        let group = tally[&(OUTSIDE, "fused group")];
        assert_eq!((group.blocks, group.branches, group.calls), (2, 1, u64::from(n)), "{n} members: {tally:?}");
        // The function's body is its own, not the op that happened to close the group.
        assert_eq!(tally[&(FUNCTION, "fused_tiny")].blocks, 1, "{n} members: {tally:?}");
        assert_eq!(tally.values().map(|c| c.calls).sum::<u64>(), u64::from(n), "{tally:?}");
    }
}

#[test]
fn a_switch_is_counted_as_a_branch() {
    let tally = tallied(two_entry_loop);
    let switches = spirv_insts(&two_entry_loop()).iter().filter(|&&(op, _)| op == OP_SWITCH).count();
    assert_eq!(switches, 1, "{tally:?}");
    // The state machine's loop test and its switch on the next block.
    assert_eq!(tally[&(OUTSIDE, "state machine")].branches, 2, "{tally:?}");
}

#[test]
fn the_table_is_sorted_by_the_column_asked_for() {
    let tally = Tally::from([
        (("a", "op"), Count { instructions: 9, blocks: 1, ..Count::default() }),
        (("b", "op"), Count { instructions: 3, blocks: 5, ..Count::default() }),
    ]);
    let first = |by_blocks| op_tally::table(&tally, by_blocks).lines().nth(1).unwrap().split('\t').next().unwrap().to_string();
    assert_eq!((first(false).as_str(), first(true).as_str()), ("a", "b"));
}
