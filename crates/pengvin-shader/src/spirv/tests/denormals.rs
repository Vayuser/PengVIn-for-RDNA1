use std::collections::HashMap;

use crate::harness::Mode;
use crate::harness::asm::{Arg, Mods, assemble, program};
use crate::harness::instructions::{Reference, Runs, Start};

use super::super::ops::*;
use super::super::valu::log2_in_f64;
use super::super::{DenormIndependence, ShaderOptions, ShaderStage, Target, translate_gfx10_to_spirv};
use super::{assert_spirv_valid, eval_spirv_lane0, eval_spirv_lane0_traced, spirv_insts, words_to_bytes};

const IN: u64 = 0x1000_0000;
const OUT: u64 = 0x2000_0000;

/// The RTX 4060 Ti's facts (driver 620.85.02): no `DenormFlushToZero` for f32.
fn nvidia() -> Target {
    Target {
        flushes_f32_denormals: false,
        keeps_f32_denormals: false,
        denorm_independence: DenormIndependence::All,
        nvidia_shapes: true,
        turns: false,
        log2: false,
        ..Target::default()
    }
}

fn op(name: &str, srcs: usize, mods: Mods) -> Vec<u32> {
    let sources: Vec<Arg> = (1..=srcs as u8).map(Arg::V).collect();
    assemble(name, Some(Arg::V(0)), &sources, mods).unwrap()
}

fn mov(reg: u8, value: u32) -> Vec<u32> {
    assemble("v_mov_b32", Some(Arg::V(reg)), &[Arg::Lit(value)], Mods::default()).unwrap()
}

fn module(inputs: &[u32], first: u8, ops: &[Vec<u32>], loaded: bool, target: Target) -> Vec<u32> {
    let words = unvalidated_module(inputs, first, ops, loaded, target);
    assert_spirv_valid(&words_to_bytes(&words));
    words
}

fn unvalidated_module(inputs: &[u32], first: u8, ops: &[Vec<u32>], loaded: bool, target: Target) -> Vec<u32> {
    let mut insns = Vec::new();
    if loaded {
        insns.extend([mov(6, IN as u32), mov(7, (IN >> 32) as u32)]);
        for k in 0..inputs.len() as u32 {
            // global_load_dword v[first + k], v[6:7], off offset:4k
            insns.push(vec![0xdc30_8000 | (4 * k), (u32::from(first) + k) << 24 | 0x7d << 16 | 6]);
        }
    } else {
        insns.extend(inputs.iter().enumerate().map(|(k, &x)| mov(first + k as u8, x)));
    }
    insns.extend(ops.iter().cloned());
    insns.extend([mov(6, OUT as u32), mov(7, (OUT >> 32) as u32)]);
    // global_store_dword v[6:7], v0, off
    insns.push(vec![0xdc70_8000, 0x007d_0006]);
    let opts = ShaderOptions { stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1], target, ..ShaderOptions::default() };
    translate_gfx10_to_spirv(&program(&insns), &opts).unwrap().words
}

fn memory(inputs: &[u32]) -> HashMap<u64, u32> {
    inputs.iter().enumerate().map(|(k, &x)| (IN + 4 * k as u64, x)).collect()
}

fn stored(words: &[u32], inputs: &[u32]) -> u32 {
    let mut mem = memory(inputs);
    eval_spirv_lane0(words, &mut mem);
    mem[&OUT]
}

fn model(inputs: &[u32], first: u8, ops: &[Vec<u32>]) -> u32 {
    let v = inputs.iter().enumerate().map(|(k, &x)| (first + k as u8, [x; 64])).collect();
    Reference.run(&program(ops), &Start { v, ..Start::default() }).unwrap().v[0][0]
}

fn agrees(what: &str, inputs: &[u32], first: u8, ops: &[Vec<u32>], target: Target) {
    let want = model(inputs, first, ops);
    for loaded in [true, false] {
        let got = stored(&module(inputs, first, ops, loaded, target), inputs);
        assert_same(what, inputs, loaded, got, want);
    }
}

fn assert_same(what: &str, inputs: &[u32], loaded: bool, got: u32, want: u32) {
    let same = got == want || f32::from_bits(got).is_nan() && f32::from_bits(want).is_nan();
    assert!(same, "{what} {inputs:08x?} (loaded {loaded}): translated {got:#010x}, interpreter {want:#010x}");
}

fn declares_flush(words: &[u32]) -> bool {
    let insts = spirv_insts(words);
    let mode = insts.iter().any(|&(op, a)| op == OP_EXECUTION_MODE && a[1] == EXEC_MODE_DENORM_FLUSH_TO_ZERO && a[2] == 32);
    let cap = insts.iter().any(|&(op, a)| op == OP_CAPABILITY && a[0] == CAP_DENORM_FLUSH_TO_ZERO);
    assert_eq!(mode, cap, "the mode and its capability go together");
    mode
}

fn flushes(words: &[u32]) -> usize {
    let insts = spirv_insts(words);
    let u32_ty: Vec<u32> = insts.iter().filter(|&&(op, a)| op == OP_TYPE_INT && a[1] == 32 && a[2] == 0).map(|&(_, a)| a[0]).collect();
    let exponent: Vec<u32> = insts
        .iter()
        .filter(|&&(op, a)| op == OP_CONSTANT && u32_ty.contains(&a[0]) && a[2] == 0x7f80_0000)
        .map(|&(_, a)| a[1])
        .collect();
    insts.iter().filter(|&&(op, a)| op == OP_BITWISE_AND && a[2..].iter().any(|id| exponent.contains(id))).count()
}

fn alone(code: &[u8], target: Target) -> Vec<u32> {
    let opts = ShaderOptions { stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1], target, harness: Some(Mode { trace: false, block: None, loads: None }), ..ShaderOptions::default() };
    let compiled = translate_gfx10_to_spirv(code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    compiled.words
}

#[test]
fn the_card_rows_with_denormals_follow_the_interpreter_on_a_host_that_cannot_flush() {
    let cases: &[(&str, &[u32])] = &[
        // No +0 against -0 after the flush: which of the two a host's min or max gives is its own.
        ("v_min_f32", &[0x0000_0001, 0x3f80_0000]),
        ("v_max_f32", &[0x807f_ffff, 0xbf80_0000]),
        ("v_min3_f32", &[0x0000_0001, 0x3f80_0000, 0x4000_0000]),
        ("v_max3_f32", &[0x807f_ffff, 0xbf80_0000, 0xc000_0000]),
        ("v_med3_f32", &[0xbf80_0000, 0x3eff_ffff, 0x0040_0000]),
        ("v_floor_f32", &[0x807f_ffff]),
        ("v_ceil_f32", &[0x0000_0001]),
        ("v_fract_f32", &[0x807f_ffff]),
        ("v_mul_f32", &[0x1e80_0000, 0x2000_0000]),
        ("v_add_f32", &[0x0040_0000, 0x8000_0000]),
        ("v_add_f32", &[0x0080_0001, 0x8080_0000]),
        ("v_sub_f32", &[0x0080_0001, 0x0080_0000]),
        ("v_subrev_f32", &[0x0080_0000, 0x0080_0001]),
        ("v_fma_f32", &[0x3fc0_0000, 0x0080_0000, 0x8080_0000]),
        ("v_cvt_flr_i32_f32", &[0x8000_0001]),
        ("v_mov_b32", &[0x0000_0001]),
    ];
    assert!(!declares_flush(&module(cases[0].1, 1, &[op(cases[0].0, 2, Mods::default())], true, nvidia())));
    for &(name, inputs) in cases {
        agrees(name, inputs, 1, &[op(name, inputs.len(), Mods::default())], nvidia());
    }
}

#[test]
fn a_compare_sees_a_denormal_as_zero() {
    let ops = [
        assemble("v_cmp_eq_f32", None, &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        assemble("v_cndmask_b32", Some(Arg::V(0)), &[Arg::Code(128), Arg::Code(129), Arg::S(106)], Mods::default()).unwrap(),
    ];
    agrees("v_cmp_eq_f32", &[0x8000_0001, 0x0000_0000], 1, &ops, nvidia());
}

#[test]
fn a_logarithm_follows_the_interpreter_on_a_host_without_the_cards_own() {
    let inputs = [
        0x3f7f_ffff, 0x3f80_0001, 0x3f7f_0000, 0x3f80_1000, 0x3f80_0000,
        0x3f35_04f3, 0x3f35_04f4, 0x3fb5_04f3, 0x3fb5_04f4,
        0x3f00_0000, 0x4000_0000, 0x4049_0fdb, 0x0080_0000, 0x7f7f_ffff, 0x2f80_0123,
        0x0000_0001, 0x807f_ffff, 0x0000_0000, 0x8000_0000, 0xbf80_0000, 0xff80_0000, 0x7f80_0000, 0x7fc0_0000,
    ];
    for x in inputs {
        let ops = [op("v_log_f32", 1, Mods::default())];
        agrees("v_log_f32", &[x], 1, &ops, nvidia());
        assert_eq!(stored(&module(&[x], 1, &ops, true, nvidia()), &[x]), log2_in_f64(x), "{x:#010x}");
    }
}

#[test]
fn the_integer_logarithm_is_the_f64_forms_bit_for_bit() {
    integer_logarithm_matches(0x40, 1, 104_729 * 16, 1_500);
}

fn integer_logarithm_matches(around_one: u32, near_step: usize, spread_step: usize, more_than: usize) {
    let ops = [op("v_log_f32", 1, Mods::default())];
    let words = module(&[0], 1, &ops, true, nvidia());
    let near_one = (0x3f80_0000 - around_one..0x3f80_0000 + around_one).step_by(near_step);
    let spread = (0x0080_0000..0x7f80_0000).step_by(spread_step);
    let double_rounded = (1..255).map(|e| e << 23 | 0x0e_c4c1);
    let roots = [0x3f35_04f2, 0x3f35_04f3, 0x3f35_04f4, 0x3fb5_04f2, 0x3fb5_04f3, 0x3fb5_04f4, 0x7f7f_ffff, 0x0080_0000];
    let mut wrong = Vec::new();
    let mut n = 0;
    for x in near_one.chain(spread).chain(double_rounded).chain(roots) {
        n += 1;
        let (got, want) = (stored(&words, &[x]), log2_in_f64(x));
        if got != want {
            wrong.push(format!("{x:#010x}: translated {got:#010x}, f64 form {want:#010x}"));
        }
    }
    assert!(n > more_than, "only {n} inputs");
    assert!(wrong.is_empty(), "{} of {n} wrong:\n{}", wrong.len(), wrong[..wrong.len().min(20)].join("\n"));
}

#[test]
fn the_wide_logarithm_is_within_an_ulp_of_the_rounded_one() {
    let near_one = 0x3f80_0000 - 0x1_0000..0x3f80_0000 + 0x1_0000;
    let spread = (0x0080_0000..0x7f80_0000).step_by(4099);
    for x in near_one.chain(spread) {
        let want = (f64::from(f32::from_bits(x)).log2() as f32).to_bits();
        let got = log2_in_f64(x);
        let ulps = (got as i32).wrapping_sub(want as i32).unsigned_abs();
        assert!(ulps <= 1 || got & 0x7fff_ffff == 0 && want & 0x7fff_ffff == 0, "{x:#010x}: {got:#010x}, rounded {want:#010x}");
    }
}

#[test]
fn lds_min_and_max_compare_flushed_values() {
    for (name, inputs) in [
        ("ds_min_f32", [0x0000_0001, 0x3f80_0000, 0]),
        ("ds_min_f32", [0x3f80_0000, 0x0000_0001, 0]),
        ("ds_max_f32", [0x807f_ffff, 0xbf80_0000, 0]),
        ("ds_max_f32", [0xbf80_0000, 0x807f_ffff, 0]),
    ] {
        let ops = [
            assemble("ds_write_b32", None, &[Arg::V(3), Arg::V(1)], Mods::default()).unwrap(),
            assemble(name, None, &[Arg::V(3), Arg::V(2)], Mods::default()).unwrap(),
            assemble("ds_read_b32", Some(Arg::V(0)), &[Arg::V(3)], Mods::default()).unwrap(),
        ];
        agrees(name, &inputs, 1, &ops, nvidia());
    }
}

#[test]
fn a_host_that_can_flush_gets_the_mode_and_no_flush_of_ours() {
    let inputs = [0x1e80_0000, 0x2000_0000];
    let words = module(&inputs, 1, &[op("v_mul_f32", 2, Mods::default())], true, Target::default());
    assert!(declares_flush(&words));
    assert_eq!(flushes(&words), 0);
    let mut mem = memory(&inputs);
    assert_eq!(eval_spirv_lane0_traced(&words, &mut mem), (OUT..OUT + 4).collect());
}

#[test]
fn a_host_that_can_flush_only_with_every_width_gets_our_flush() {
    let coupled = Target { denorm_independence: DenormIndependence::None, ..Target::default() };
    let inputs = [0x9e80_0000, 0x2000_0000];
    let ops = [op("v_mul_f32", 2, Mods::default())];
    assert!(!declares_flush(&module(&inputs, 1, &ops, true, coupled)));
    agrees("v_mul_f32", &inputs, 1, &ops, coupled);
}

#[test]
fn cube_compares_flushed_coordinates_and_returns_the_selected_source_bits() {
    let cases = [
        [0x007f_ffff, 0x8000_0001, 0],
        [0x3f80_0000, 0x4000_0000, 0x0000_0001],
        [0x4000_0000, 0x3f80_0000, 0x0000_0001],
        [0xbf80_0000, 0xc000_0000, 0x8000_0001],
        [0x0000_0003, 0x8000_0002, 0x0000_0001],
        [0x0000_0001, 0x0000_0001, 0x8000_0002],
        [0x0000_0003, 0x3f80_0000, 0x0000_0000],
    ];
    for inputs in cases {
        for name in ["v_cubeid_f32", "v_cubesc_f32", "v_cubetc_f32", "v_cubema_f32"] {
            agrees(name, &inputs, 1, &[op(name, 3, Mods::default())], nvidia());
        }
    }
    for name in ["v_cubesc_f32", "v_cubetc_f32"] {
        agrees(name, &[0x0000_0003, 0x3f80_0000, 0x0000_0000], 1, &[op(name, 3, Mods { omod: 1, ..Mods::default() })], nvidia());
    }
}

#[test]
fn mac_reads_the_old_destination_as_a_flushed_f32() {
    for inputs in [[0x007f_ffff, 0x0080_0000, 0x3f80_0000], [0x0080_0000, 0x1e80_0000, 0x2000_0000]] {
        for name in ["v_mac_f32", "v_fmac_f32"] {
            agrees(name, &inputs, 0, &[op(name, 2, Mods::default())], nvidia());
        }
    }
}

#[test]
fn mad_flushes_its_product_and_fma_keeps_it_fused() {
    let inputs = [0x1e80_0000, 0x2000_0000, 0x0080_0000];
    for name in ["v_mad_f32", "v_fma_f32"] {
        agrees(name, &inputs, 1, &[op(name, 3, Mods::default())], nvidia());
    }
}

#[test]
fn output_modifiers_see_the_flushed_result() {
    for (inputs, mods) in [
        ([0x0080_0000, 0x3f00_0000], Mods { omod: 1, ..Mods::default() }),
        ([0x0080_0000, 0x3f80_0000], Mods { omod: 3, ..Mods::default() }),
        ([0x9e80_0000, 0x2000_0000], Mods { clamp: true, ..Mods::default() }),
        ([0x0040_0000, 0x3f80_0000], Mods { abs: 1, neg: 2, ..Mods::default() }),
        // abs before neg on one source: -|a| * -b is positive and rounds to FLT_MIN from below.
        ([0xbf7f_ffff, 0x0080_0000], Mods { abs: 1, neg: 3, ..Mods::default() }),
    ] {
        agrees("v_mul_f32", &inputs, 1, &[op("v_mul_f32", 2, mods)], nvidia());
    }
    for omod in 1..=3 {
        for (name, inputs) in [("v_min_f32", [0x807f_ffff, 0x8000_0000]), ("v_max_f32", [0x807f_ffff, 0x8000_0000]), ("v_add_f32", [0x807f_ffff, 0x8000_0000])] {
            agrees(name, &inputs, 1, &[op(name, 2, Mods { omod, ..Mods::default() })], nvidia());
        }
    }
}

#[test]
fn mixed_fma_flushes_its_single_precision_sources_and_result() {
    let mix = assemble("v_fma_mix_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2), Arg::V(3)], Mods::default()).unwrap();
    for inputs in [[1, 0x7f7f_ffff, 0], [0x9e80_0000, 0x2000_0000, 0]] {
        agrees("v_fma_mix_f32", &inputs, 1, std::slice::from_ref(&mix), nvidia());
    }
}

#[test]
fn fract_stays_below_one_and_propagates_nan() {
    for input in [0x8080_0000, 0x7fc0_1234, 0x7f80_0000] {
        for target in [nvidia(), Target::default()] {
            agrees("v_fract_f32", &[input], 1, &[op("v_fract_f32", 1, Mods::default())], target);
        }
    }
}

#[test]
fn a_product_of_one_register_flushes_it_once_and_its_result_once() {
    let mul = program(&[assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(1)], Mods::default()).unwrap()]);
    assert_eq!(flushes(&alone(&mul, nvidia())), 2);
    assert_eq!(flushes(&alone(&mul, Target::default())), 0);
}

#[test]
fn results_the_evaluator_cannot_decide_are_flushed() {
    let wrong: Vec<_> = [
        ("v_mad_legacy_f32", 3, 4),
        ("v_mac_legacy_f32", 2, 4),
        ("v_exp_f32", 1, 2),
        ("v_rcp_f32", 1, 2),
        ("v_ldexp_f32", 2, 2),
        ("v_cvt_f32_f64", 1, 1),
        ("v_div_fmas_f32", 3, 4),
        ("v_div_fixup_f32", 3, 4),
    ]
    .into_iter()
    .map(|(name, srcs, want)| {
        let code = program(&[op(name, srcs, Mods::default())]);
        (name, want, flushes(&alone(&code, nvidia())), flushes(&alone(&code, Target::default())))
    })
    .filter(|&(_, want, flushed, default)| flushed != want || default != 0)
    .collect();
    assert!(wrong.is_empty(), "(op, flushes wanted, on nvidia, on the default target): {wrong:?}");
}

#[test]
fn a_sine_flushes_its_angle_once() {
    for name in ["v_sin_f32", "v_cos_f32"] {
        let code = program(&[op(name, 1, Mods { abs: 1, ..Mods::default() })]);
        assert_eq!(flushes(&alone(&code, nvidia())), 1, "{name}");
    }
}

#[test]
fn an_integer_conversion_flushes_nothing() {
    assert_eq!(flushes(&alone(&program(&[op("v_cvt_f32_u32", 1, Mods::default())]), nvidia())), 0);
}

#[test]
fn the_flush_is_integer_operations_alone() {
    let floor = program(&[op("v_floor_f32", 1, Mods::default())]);
    let count = |words: &[u32]| {
        let mut n: HashMap<u32, i32> = HashMap::new();
        for (op, _) in spirv_insts(words) {
            *n.entry(op).or_default() += 1;
        }
        n
    };
    let (ours, theirs) = (count(&alone(&floor, nvidia())), count(&alone(&floor, Target::default())));
    let mut added: Vec<(u32, i32)> = ours.iter().map(|(&op, &k)| (op, k - theirs.get(&op).copied().unwrap_or(0))).filter(|&(_, k)| k != 0).collect();
    added.sort_unstable();
    let declared = [(OP_CAPABILITY, -1), (OP_EXECUTION_MODE, -1)];
    added.retain(|e| !declared.contains(e));
    let integer = [OP_CONSTANT, OP_BITCAST, OP_BITWISE_AND, OP_I_EQUAL, OP_SELECT];
    let other: Vec<_> = added.iter().filter(|&&(op, n)| n < 0 || !integer.contains(&op)).collect();
    assert!(other.is_empty(), "the flush adds or removes something but integer operations: {other:?}");
    assert!(added.iter().any(|&(op, _)| op == OP_BITWISE_AND), "the exponent is read off the bits: {added:?}");
}

#[test]
fn dot_and_interpolation_flush_their_f32_accumulators_and_results() {
    for (name, srcs) in [("v_dot2c_f32_f16", 2), ("v_dot2_f32_f16", 3)] {
        let code = program(&[op(name, srcs, Mods::default())]);
        assert_eq!(flushes(&alone(&code, nvidia())), 2, "{name}");
        assert_eq!(flushes(&alone(&code, Target::default())), 0, "{name}");
    }
    // Each followed by exp mrt0 v2, v3, v2, v3 done vm. A pair the driver interpolates flushes
    // its two results. p1 or p2 alone is worked out per vertex: it flushes its coordinate, its
    // result and, for p2, the accumulator.
    const P1: u32 = 0xc808_0000; // v_interp_p1_f32 v2, v0, attr0.x
    const P2: u32 = 0xc809_0001; // v_interp_p2_f32 v2, v1, attr0.x
    for (interp, per_vertex, want) in [(&[P1, P2][..], false, 2), (&[P1], true, 2), (&[P2], true, 3)] {
        let mut words = interp.to_vec();
        words.extend([0xf800_180f, 0x0302_0302, 0xbf81_0000]);
        for (target, want) in [(nvidia(), want), (Target::default(), 0)] {
            let opts = ShaderOptions { stage: ShaderStage::Pixel, wave64: false, ps_input_addr: 0x2, target, ..ShaderOptions::default() };
            let module = translate_gfx10_to_spirv(&words_to_bytes(&words), &opts).unwrap().words;
            assert_spirv_valid(&words_to_bytes(&module));
            assert_eq!(spirv_insts(&module).iter().any(|&(op, a)| op == OP_DECORATE && a[1] == DEC_PER_VERTEX_KHR), per_vertex);
            assert_eq!(flushes(&module), want, "{interp:08x?}");
        }
    }
}

#[test]
fn a_flush_made_in_one_arm_is_not_reused_after_it() {
    let ops = [
        vec![0xbf06_8000],
        vec![0xbf85_0001],
        assemble("v_add_f32", Some(Arg::V(2)), &[Arg::V(1), Arg::V(1)], Mods::default()).unwrap(),
        assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(1)], Mods::default()).unwrap(),
    ];
    let prog = crate::gfx10::exec::Program::new(&program(&ops), false).unwrap();
    assert_eq!(prog.insts[1].name(), Some("s_cbranch_scc1"));
    let words = module(&[0x0000_0001], 1, &ops, true, nvidia());
    assert_eq!(stored(&words, &[0x0000_0001]), model(&[0x0000_0001], 1, &ops));
}

#[test]
fn a_program_keeping_single_denormals_is_refused_by_every_route() {
    use super::super::program_id;
    use crate::gfx10::{Fields, decode};
    const END: u32 = 0xbf81_0000;
    const NOP: u32 = 0xbf80_0000;
    const SCC0_OVER_ONE: u32 = 0xbf84_0001;
    const ROUND_MODE: u32 = 0xbfa4_0000;
    const DENORM_MODE: u32 = 0xbfa5_0000;
    let setreg_imm = |at: u32, size: u32| 0xb000_0000 | 0x15 << 23 | (size - 1) << 11 | at << 6 | 1;
    let setreg_sgpr = |at: u32, size: u32| 0xb000_0000 | 0x13 << 23 | (size - 1) << 11 | at << 6 | 1;
    let not_mode = |word: u32| word & !0x3f | 3;
    let cases: Vec<(Vec<u32>, u8, &str, Option<&str>)> = vec![
        (vec![END], 0xd0, "", Some("RSRC1 FLOAT_MODE 0xd0")),
        (vec![END], 0xe0, "", Some("RSRC1 FLOAT_MODE 0xe0")),
        (vec![END], 0xf0, "", Some("RSRC1 FLOAT_MODE 0xf0")),
        (vec![NOP, DENORM_MODE | 0xd, END], 0xc0, "s_denorm_mode 0xd", Some("at 0x4: s_denorm_mode 0xd")),
        (vec![DENORM_MODE | 0xe, END], 0xc0, "s_denorm_mode 0xe", Some("at 0x0: s_denorm_mode 0xe")),
        (vec![SCC0_OVER_ONE, NOP, DENORM_MODE | 0xd, END], 0xc0, "s_denorm_mode 0xd", Some("at 0x8: s_denorm_mode 0xd")),
        (vec![setreg_imm(4, 1), 1, END], 0xc0, "s_setreg_imm32_b32 1 4 1", Some("at 0x0: s_setreg_imm32_b32 hwreg(MODE, 4, 1), 0x1")),
        (vec![setreg_imm(5, 1), 1, END], 0xc0, "s_setreg_imm32_b32 1 5 1", Some("at 0x0: s_setreg_imm32_b32 hwreg(MODE, 5, 1), 0x1")),
        (vec![setreg_imm(3, 2), 2, END], 0xc0, "s_setreg_imm32_b32 1 3 2", Some("at 0x0: s_setreg_imm32_b32 hwreg(MODE, 3, 2), 0x2")),
        (vec![NOP, setreg_imm(0, 8), 0xf0, END], 0xc0, "s_setreg_imm32_b32 1 0 8", Some("at 0x4: s_setreg_imm32_b32 hwreg(MODE, 0, 8), 0xf0")),
        (vec![setreg_imm(0, 32), 0xf0, END], 0xc0, "s_setreg_imm32_b32 1 0 32", Some("at 0x0: s_setreg_imm32_b32 hwreg(MODE, 0, 32), 0xf0")),
        (vec![setreg_sgpr(4, 2), END], 0xc0, "s_setreg_b32 1 4 2", Some("at 0x0: s_setreg_b32 hwreg(MODE, 4, 2), s0")),
        (vec![setreg_sgpr(0, 8), END], 0xc0, "s_setreg_b32 1 0 8", Some("at 0x0: s_setreg_b32 hwreg(MODE, 0, 8), s0")),
        (vec![setreg_sgpr(4, 1), END], 0xc0, "s_setreg_b32 1 4 1", Some("at 0x0: s_setreg_b32 hwreg(MODE, 4, 1), s0")),
        (vec![setreg_sgpr(5, 1), END], 0xc0, "s_setreg_b32 1 5 1", Some("at 0x0: s_setreg_b32 hwreg(MODE, 5, 1), s0")),
        (vec![END], 0xc0, "", None),
        (vec![END], 0xcc, "", None),
        (vec![ROUND_MODE | 0xc, END], 0xc0, "s_round_mode 0xc", None),
        (vec![DENORM_MODE | 0xc, END], 0xc0, "s_denorm_mode 0xc", None),
        (vec![DENORM_MODE | 0x1c, END], 0xc0, "s_denorm_mode 0x1c", None),
        (vec![setreg_imm(2, 2), 3, END], 0xc0, "s_setreg_imm32_b32 1 2 2", None),
        (vec![setreg_imm(4, 4), 0xc, END], 0xc0, "s_setreg_imm32_b32 1 4 4", None),
        (vec![setreg_imm(0, 8), 0xcc, END], 0xc0, "s_setreg_imm32_b32 1 0 8", None),
        (vec![setreg_imm(31, 1), 1, END], 0xc0, "s_setreg_imm32_b32 1 31 1", None),
        (vec![setreg_imm(4, 1), 2, END], 0xc0, "s_setreg_imm32_b32 1 4 1", None),
        (vec![not_mode(setreg_imm(4, 2)), 3, END], 0xc0, "s_setreg_imm32_b32 3 4 2", None),
        (vec![setreg_sgpr(2, 2), END], 0xc0, "s_setreg_b32 1 2 2", None),
    ];
    let mode_writes = |code: &[u8]| -> String {
        let insts = decode(code).unwrap();
        let writes: Vec<String> = insts
            .iter()
            .filter_map(|inst| match (inst.name()?, inst.fields(false)) {
                (name @ ("s_round_mode" | "s_denorm_mode"), Fields::Sopp { imm }) => Some(format!("{name} {imm:#x}")),
                (name @ ("s_setreg_imm32_b32" | "s_setreg_b32"), Fields::Sop { imm: Some(f), .. }) => {
                    Some(format!("{name} {} {} {}", f & 0x3f, f >> 6 & 0x1f, (f >> 11) + 1))
                }
                _ => None,
            })
            .collect();
        writes.join(", ")
    };
    let mut wrong = Vec::new();
    for (program, float_mode, writes, refusal) in &cases {
        let code = words_to_bytes(program);
        let decoded = mode_writes(&code);
        if decoded != *writes {
            wrong.push(format!("{program:08x?} decodes to {decoded:?}, not {writes:?}"));
            continue;
        }
        let opts = ShaderOptions { stage: ShaderStage::Compute, float_mode: *float_mode, ..ShaderOptions::default() };
        let result = translate_gfx10_to_spirv(&code, &opts).map(|_| ()).map_err(|e| e.to_string());
        let named = format!("(program {:08x})", program_id(&code));
        let right = match (&result, refusal) {
            (Ok(()), None) => true,
            (Err(why), Some(names)) => why.contains(names) && why.contains("single precision denormals") && why.contains(&named),
            _ => false,
        };
        if !right {
            wrong.push(format!("{program:08x?} from {float_mode:#04x}: {result:?}, wanted {refusal:?} {named}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn three_sources(name: &str, [a, b, c]: [u32; 3]) -> (Vec<u32>, u8, Vec<u32>) {
    let mut code = op(name, if name.contains("mac") || name.contains("mk") || name.contains("ak") { 2 } else { 3 }, Mods::default());
    match name {
        _ if name.contains("mac") => (vec![c, a, b], 0, code),
        _ if name.contains("mk") => {
            code.push(b);
            (vec![a, c], 1, code)
        }
        _ if name.contains("ak") => {
            code.push(c);
            (vec![a, b], 1, code)
        }
        _ => (vec![a, b, c], 1, code),
    }
}

#[test]
fn a_product_that_rounds_to_flt_min_from_below_is_a_signed_zero() {
    for inputs in [
        [0x3f7f_ffff, 0x0080_0000],
        [0xbf7f_ffff, 0x0080_0000],
        [0x3f80_0000, 0x0080_0000],
        [0x0000_0000, 0x0080_0000],
        [0x8000_0000, 0x7f80_0000],
        [0x7fc0_0000, 0x0080_0000],
        [0x7f80_0000, 0x0080_0000],
        [0x3f40_0000, 0x00c0_0000],
        [0x3ec0_0000, 0x00c0_0000],
        // A denormal factor flushes first: unflushed, 2^-127 * 2 is exactly FLT_MIN.
        [0x0040_0000, 0x4000_0000],
    ] {
        // The legacy form's abs of a NaN is the host's.
        let names: &[&str] = if inputs[0] == 0x7fc0_0000 { &["v_mul_f32"] } else { &["v_mul_f32", "v_mul_legacy_f32"] };
        for &name in names {
            agrees(name, &inputs, 1, &[op(name, 2, Mods::default())], nvidia());
        }
    }
}

#[test]
fn products_around_flt_min_agree_with_the_interpreter() {
    let near_one = [0x3f7f_fffe, 0x3f7f_ffff, 0x3f80_0000, 0x3f80_0001, 0x3f00_0000, 0x3f00_0001, 0x3eff_ffff];
    let near_min = [0x0080_0000, 0x0080_0001, 0x0100_0000, 0x00ff_ffff, 0x00c0_0000, 0x0100_0001];
    for (name, srcs) in [("v_mul_f32", 2), ("v_mul_legacy_f32", 2), ("v_mad_f32", 3)] {
        let ops = [op(name, srcs, Mods::default())];
        // One module reads its inputs from memory; the literal ones differ only in their constants.
        let loaded = module(&[0; 3][..srcs], 1, &ops, true, nvidia());
        let mut literal_validated = false;
        for a in near_one {
            for b in near_min {
                for sign in [0, 0x8000_0000] {
                    let inputs = &[a | sign, b, 0][..srcs];
                    let want = model(inputs, 1, &ops);
                    assert_same(name, inputs, true, stored(&loaded, inputs), want);
                    let literal = unvalidated_module(inputs, 1, &ops, false, nvidia());
                    if !std::mem::replace(&mut literal_validated, true) {
                        assert_spirv_valid(&words_to_bytes(&literal));
                    }
                    assert_same(name, inputs, false, stored(&literal, inputs), want);
                }
            }
        }
    }
}

/// One fma's sign both flushes a denormal product and settles a rounded FLT_MIN, so products from
/// below the smallest denormal to above FLT_MIN, and the specials, must all agree.
#[test]
fn products_across_the_denormal_range_agree_with_the_interpreter() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut rows: Vec<[u32; 2]> = vec![
        [0x0000_0000, 0x0080_0000],
        [0x8000_0000, 0x3f80_0000],
        [0x7f80_0000, 0x0000_0001],
        [0xff80_0000, 0x0080_0000],
        [0x7fc0_0000, 0x0080_0000],
        [0x0000_0001, 0x7f00_0000],
        [0x007f_ffff, 0x4000_0000],
    ];
    let (mut below, mut denormal) = (0, 0);
    while rows.len() < 4000 {
        let r = next();
        let a = (r as u32 & 0x8000_0000) | (1 + (r >> 8) as u32 % 254) << 23 | (r >> 32) as u32 & 0x7f_ffff;
        // The exact product's exponent: from 2^-160 to 2^-120.
        let e = -160 + (next() % 41) as i32;
        let t = (2f64.powi(e) * (1.0 + (next() % (1 << 23)) as f64 / f64::from(1u32 << 23))) as f32;
        let q = f64::from(t) / f64::from(f32::from_bits(a & 0x7fff_ffff));
        let mut b = (q as f32).to_bits() | (next() as u32 & 0x8000_0000);
        if next() % 16 == 0 {
            // A denormal factor: the console flushes it first.
            b = (next() as u32 & 0x807f_ffff) | 1;
        }
        let (fa, fb) = (f32::from_bits(a), f32::from_bits(b));
        if !fb.is_finite() || fb == 0.0 {
            continue;
        }
        let exact = f64::from(fa).abs() * f64::from(fb).abs();
        if fb.is_normal() && exact < f64::from(f32::MIN_POSITIVE) {
            below += 1;
        }
        if (fa * fb).is_subnormal() {
            denormal += 1;
        }
        rows.push([a, b]);
    }
    assert!(below > 1000 && denormal > 500, "drawn: {below} below 2^-126, {denormal} denormal on the host, of {}", rows.len());
    for name in ["v_mul_f32", "v_mul_legacy_f32"] {
        let ops = [op(name, 2, Mods::default())];
        let words = module(&[0, 0], 1, &ops, true, nvidia());
        let wrong: Vec<String> = rows
            .iter()
            // The legacy form's abs of a NaN is the host's.
            .filter(|row| name == "v_mul_f32" || !f32::from_bits(row[0]).is_nan())
            .filter_map(|row| {
                let (got, want) = (stored(&words, row), model(row, 1, &ops));
                (got != want).then(|| format!("{name} {:#010x} * {:#010x}: translated {got:#010x}, interpreter {want:#010x}", row[0], row[1]))
            })
            .collect();
        assert!(wrong.is_empty(), "{} of {} wrong:\n{}", wrong.len(), rows.len(), wrong[..wrong.len().min(20)].join("\n"));
    }
}

#[test]
fn products_at_flt_min_agree_with_the_interpreter() {
    drawn_products_at_flt_min_agree(300);
}

fn drawn_products_at_flt_min_agree(count: usize) {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut rows = Vec::new();
    let mut tiny = 0;
    while rows.len() < count {
        let r = next();
        let a = (r as u32 & 0x8000_0000) | (1 + (r >> 8) as u32 % 254) << 23 | (r >> 32) as u32 & 0x7f_ffff;
        let q = f32::MIN_POSITIVE / f32::from_bits(a & 0x7fff_ffff);
        if !q.is_normal() {
            continue;
        }
        let b = (q.to_bits() as i64 + (next() % 5) as i64 - 2) as u32 | (next() as u32 & 0x8000_0000);
        if !f32::from_bits(b).is_normal() || (f32::from_bits(a) * f32::from_bits(b)).to_bits() & 0x7fff_ffff != 0x0080_0000 {
            continue;
        }
        if f64::from(f32::from_bits(a)).abs() * f64::from(f32::from_bits(b)).abs() < f64::from(f32::MIN_POSITIVE) {
            tiny += 1;
        }
        rows.push([a, b]);
    }
    assert!(tiny > count / 6 && tiny < count * 5 / 6, "both decisions drawn: {tiny} tiny of {}", rows.len());
    for name in ["v_mul_f32", "v_mul_legacy_f32"] {
        let ops = [op(name, 2, Mods::default())];
        let words = module(&[0, 0], 1, &ops, true, nvidia());
        let wrong: Vec<String> = rows
            .iter()
            .filter_map(|row| {
                let (got, want) = (stored(&words, row), model(row, 1, &ops));
                (got != want).then(|| format!("{name} {:#010x} * {:#010x}: translated {got:#010x}, interpreter {want:#010x}", row[0], row[1]))
            })
            .collect();
        assert!(wrong.is_empty(), "{} of {} wrong:\n{}", wrong.len(), rows.len(), wrong[..wrong.len().min(20)].join("\n"));
    }
}

#[test]
fn registers_written_before_a_settled_product_read_the_same_after_it() {
    let ops = [
        assemble("v_add_f32", Some(Arg::V(4)), &[Arg::V(2), Arg::V(2)], Mods::default()).unwrap(),
        op("v_mul_f32", 2, Mods::default()),
        assemble("v_add_f32", Some(Arg::V(0)), &[Arg::V(0), Arg::V(4)], Mods::default()).unwrap(),
    ];
    agrees("v_mul_f32 then v_add_f32", &[0x3f7f_ffff, 0x0080_0000], 1, &ops, nvidia());
}

#[test]
fn mad_adds_the_settled_product() {
    for inputs in [
        [0xbf7f_ffff, 0x0080_0000, 0],
        [0x3f7f_ffff, 0x0080_0000, 0x8000_0000],
        [0x3f7f_ffff, 0x0080_0000, 0x0080_0000],
        [0x3f40_0000, 0x00c0_0000, 0],
        [0x3ec0_0000, 0x00c0_0000, 0x0080_0000],
        // -0 + -0 is the only sum that is -0: it shows the product settled to -0.
        [0xbf7f_ffff, 0x0080_0000, 0x8000_0000],
    ] {
        for name in ["v_mad_f32", "v_mac_f32", "v_madmk_f32", "v_madak_f32"] {
            let (inputs, first, code) = three_sources(name, inputs);
            agrees(name, &inputs, first, &[code], nvidia());
        }
    }
}

#[test]
fn a_fused_result_that_rounds_to_flt_min_from_below_is_a_signed_zero() {
    for inputs in [
        [0x3f7f_ffff, 0x0080_0000, 0],
        [0xbf7f_ffff, 0x0080_0000, 0x8000_0000],
        [0xb3a0_0000, 0x0100_0000, 0x0080_0001],
        [0x3f80_0000, 0x0080_0000, 0],
        // Below FLT_MIN by 2^-252, which the interpreter's double rounds away.
        [0x0080_0000, 0x0080_0000, 0x8080_0000],
    ] {
        for name in ["v_fma_f32", "v_fmac_f32", "v_fmamk_f32", "v_fmaak_f32", "v_fma_mix_f32", "v_mad_legacy_f32", "v_mac_legacy_f32"] {
            let (inputs, first, code) = three_sources(name, inputs);
            agrees(name, &inputs, first, &[code], nvidia());
        }
    }
}

#[test]
fn fused_sums_at_flt_min_agree_with_the_interpreter() {
    drawn_fused_sums_at_flt_min_agree(400);
}

fn drawn_fused_sums_at_flt_min_agree(count: usize) {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let flush = |x: u32| {
        if x & 0x7f80_0000 == 0 {
            x & 0x8000_0000
        } else {
            x
        }
    };
    let mut rows = Vec::new();
    let (mut tiny, mut kept) = (0, 0);
    while rows.len() < count {
        let significand = |r: u64, s: u64| match r % 4 {
            0 => 0,
            1 => 0x7f_ffff,
            _ => s as u32 & 0x7f_ffff,
        };
        let ea = (next() % 254) as i32 + 1;
        let eb = -300 + (next() % 361) as i32 - (ea - 127) + 127;
        if !(1..=254).contains(&eb) {
            continue;
        }
        let a = (next() as u32 & 0x8000_0000) | (ea as u32) << 23 | significand(next(), next());
        let b = (next() as u32 & 0x8000_0000) | (eb as u32) << 23 | significand(next(), next());
        let product = f64::from(f32::from_bits(a)) * f64::from(f32::from_bits(b));
        let target = if next() & 1 == 0 { 1.0 } else { -1.0 } * f64::from(f32::MIN_POSITIVE);
        let finer = if next() % 3 == 0 {
            2f64.powi(-((next() % 40) as i32))
        } else {
            1.0
        };
        let delta = ((next() % 9) as f64 - 4.0) * 2f64.powi(-151) * finer;
        let c = (((target + delta) - product) as f32).to_bits();
        let c = match next() % 5 {
            0 => c.wrapping_add(1),
            1 => c.wrapping_sub(1),
            _ => c,
        };
        let (a, b, c) = (flush(a), flush(b), flush(c));
        let sum = f32::from_bits(a).mul_add(f32::from_bits(b), f32::from_bits(c));
        if flush(sum.to_bits()) & 0x7fff_ffff != 0x0080_0000 {
            continue;
        }
        let exact = f64::from(f32::from_bits(a))
            .mul_add(f64::from(f32::from_bits(b)), f64::from(f32::from_bits(c)));
        if exact.abs() < f64::from(f32::MIN_POSITIVE) {
            tiny += 1;
        }
        if (exact.abs() - f64::from(f32::MIN_POSITIVE)).abs() < 2f64.powi(-170)
            && exact.abs() == f64::from(f32::MIN_POSITIVE)
            && (product.abs() < 2f64.powi(-170))
        {
            kept += 1;
        }
        rows.push([a, b, c]);
    }
    assert!(
        tiny > count / 8 && tiny < count * 7 / 8,
        "both decisions drawn: {tiny} tiny of {}",
        rows.len()
    );
    assert!(
        kept > 0,
        "some sums the double rounds to FLT_MIN from below"
    );
    let ops = [op("v_fma_f32", 3, Mods::default())];
    let words = module(&[0, 0, 0], 1, &ops, true, nvidia());
    let mut wrong = Vec::new();
    for row in &rows {
        let (got, want) = (stored(&words, row), model(row, 1, &ops));
        if got != want {
            wrong.push(format!(
                "{row:08x?}: translated {got:#010x}, interpreter {want:#010x}"
            ));
        }
    }
    // Three sites settled under one decision: v0 first, between and last, the others on the next row.
    let fma = |d: u8, s: u8| assemble("v_fma_f32", Some(Arg::V(d)), &[Arg::V(s), Arg::V(s + 1), Arg::V(s + 2)], Mods::default()).unwrap();
    for place in 0..3 {
        let mut ops = vec![fma(20, 11), fma(21, 11)];
        ops.insert(place, fma(0, 8));
        let words = module(&[0; 6], 8, &ops, true, nvidia());
        for (k, row) in rows.iter().enumerate() {
            let next = rows[(k + 1) % rows.len()];
            let inputs = [row[0], row[1], row[2], next[0], next[1], next[2]];
            let (got, want) = (stored(&words, &inputs), model(&inputs, 8, &ops));
            if got != want {
                wrong.push(format!(
                    "{row:08x?} grouped at {place}: translated {got:#010x}, interpreter {want:#010x}"
                ));
            }
        }
    }
    // A group still open when exec changes: its results were written to every lane, and the
    // decision has to reach every lane too, not only the lanes exec has on when the group closes.
    let save_exec = assemble("s_mov_b32", Some(Arg::S(10)), &[Arg::S(126)], Mods::default()).unwrap();
    let restore_exec = assemble("s_mov_b32", Some(Arg::S(126)), &[Arg::S(10)], Mods::default()).unwrap();
    // v_cmpx_gt_u32 exec, 8, v11: v11 is 0xffffffff, so exec goes to 0
    let ops = vec![save_exec, fma(0, 8), vec![0x7da8_1688], restore_exec];
    let words = module(&[0; 4], 8, &ops, true, nvidia());
    for row in &rows {
        let inputs = [row[0], row[1], row[2], u32::MAX];
        let (got, want) = (stored(&words, &inputs), model(&inputs, 8, &ops));
        if got != want {
            wrong.push(format!(
                "{row:08x?} across an exec change: translated {got:#010x}, interpreter {want:#010x}"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} wrong:\n{}",
        wrong.len(),
        rows.len(),
        wrong[..wrong.len().min(20)].join("\n")
    );
}

#[test]
fn mixed_fmas_to_a_half_agree_with_the_interpreter_at_random() {
    random_mixed_fmas_to_a_half_agree(200);
}

fn random_mixed_fmas_to_a_half_agree(count: usize) {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut pick = |near: bool| {
        let r = next();
        let e = if near { 100 + (r % 50) as u32 } else { (r >> 8) as u32 % 256 };
        let m = match (r >> 16) % 4 {
            0 => 0,
            1 => 0x7f_ffff,
            _ => (r >> 24) as u32 & 0x7f_ffff,
        };
        ((r >> 63) as u32 * 0x8000_0000) | (e << 23) | m
    };
    let mut rows = Vec::new();
    for k in 0..count {
        let near = k % 4 != 0;
        let (a, b) = (pick(near), pick(near));
        let c = if near && k % 2 == 0 {
            let p = f64::from(f32::from_bits(a)) * f64::from(f32::from_bits(b));
            ((-p * (1.0 + (k % 7) as f64 * 2f64.powi(-12))) as f32).to_bits().wrapping_add(k as u32 % 3).wrapping_sub(1)
        } else {
            pick(near)
        };
        rows.push([0x5555_aaaa, a, b, c]);
    }
    let (mut wrong, mut hosts_own) = (Vec::new(), 0);
    for name in ["v_fma_mixlo_f16", "v_fma_mixhi_f16"] {
        for clamp in [false, true] {
            let ops = [op(name, 3, Mods { clamp, ..Mods::default() })];
            for (host, target) in [("NVIDIA", nvidia()), ("stock RADV", Target::default())] {
                let words = module(&rows[0], 0, &ops, true, target);
                for row in &rows {
                    let mut mem = memory(row);
                    let undefined = eval_spirv_lane0_traced(&words, &mut mem);
                    if !undefined.is_empty() {
                        // The host's own: a NaN's payload, and an f32 denormal's conversion to a
                        // half, which the f64 form left to the host the same way.
                        let [a, b, c] = [row[1], row[2], row[3]].map(|x| f64::from(f32::from_bits(x)));
                        let nan = row[1..].iter().any(|&x| f32::from_bits(x).is_nan());
                        let below = a.mul_add(b, c).abs() < f64::from(f32::MIN_POSITIVE);
                        if !nan && !below {
                            wrong.push(format!("{host} {name} clamp {clamp} {row:08x?}: undefined"));
                        }
                        hosts_own += 1;
                        continue;
                    }
                    let (got, want) = (mem[&OUT], model(row, 0, &ops));
                    let half = |x: u32| if name == "v_fma_mixhi_f16" { x >> 16 } else { x & 0xffff };
                    let nan = |h: u32| h & 0x7c00 == 0x7c00 && h & 0x3ff != 0;
                    let same = got == want || got & !0xffff_u32.rotate_left(if name == "v_fma_mixhi_f16" { 16 } else { 0 }) == want & !0xffff_u32.rotate_left(if name == "v_fma_mixhi_f16" { 16 } else { 0 }) && nan(half(got)) && nan(half(want));
                    if !same {
                        wrong.push(format!("{host} {name} clamp {clamp} {row:08x?}: translated {got:#010x}, interpreter {want:#010x}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong[..wrong.len().min(20)].join("\n"));
    assert!(hosts_own < count * 8 / 50, "{hosts_own} of {} left to the host", count * 8);
}

#[test]
fn halving_by_the_output_scale_into_flt_min_is_a_signed_zero() {
    for inputs in [[0x00ff_ffff, 0x3f80_0000], [0x80ff_ffff, 0x3f80_0000], [0x0100_0000, 0x3f80_0000]] {
        agrees("v_mul_f32", &inputs, 1, &[op("v_mul_f32", 2, Mods { omod: 3, ..Mods::default() })], nvidia());
    }
}

#[test]
fn ldexp_into_flt_min_from_below_is_a_signed_zero() {
    for inputs in [
        [0x3fff_ffff, -127i32 as u32],
        [0xbfff_ffff, -127i32 as u32],
        [0x3f80_0000, -126i32 as u32],
        [0x3f80_0000, 0x8000_0000],
        [0x7f80_0000, 0x8000_0000],
        [0x0080_0000, 5],
    ] {
        agrees("v_ldexp_f32", &inputs, 1, &[op("v_ldexp_f32", 2, Mods::default())], nvidia());
    }
}

#[test]
fn a_reciprocal_below_flt_min_does_not_wait_on_the_drivers_divide() {
    for input in [0x7e80_0001, 0xfe80_0001, 0x7f7f_ffff] {
        for name in ["v_rcp_f32", "v_rcp_iflag_f32"] {
            agrees(name, &[input], 1, &[op(name, 1, Mods::default())], nvidia());
        }
    }
}

#[test]
fn registers_written_before_a_settled_fma_read_the_same_after_it() {
    let ops = [
        assemble("v_add_f32", Some(Arg::V(4)), &[Arg::V(2), Arg::V(2)], Mods::default()).unwrap(),
        op("v_fma_f32", 3, Mods::default()),
        assemble("v_add_f32", Some(Arg::V(0)), &[Arg::V(0), Arg::V(4)], Mods::default()).unwrap(),
    ];
    agrees("v_fma_f32 then v_add_f32", &[0x3f7f_ffff, 0x0080_0000, 0], 1, &ops, nvidia());
}

#[test]
fn a_settled_fma_in_one_arm_joins_with_the_registers_it_did_not_touch() {
    let ops = [
        assemble("v_add_f32", Some(Arg::V(4)), &[Arg::V(2), Arg::V(2)], Mods::default()).unwrap(),
        vec![0xbf06_8000],
        vec![0xbf84_0002],
        op("v_fma_f32", 3, Mods::default()),
        assemble("v_add_f32", Some(Arg::V(0)), &[Arg::V(0), Arg::V(4)], Mods::default()).unwrap(),
    ];
    let prog = crate::gfx10::exec::Program::new(&program(&ops), false).unwrap();
    assert_eq!(prog.insts[2].name(), Some("s_cbranch_scc0"));
    let inputs = [0x3f7f_ffff, 0x0080_0000, 0];
    let want = model(&inputs, 1, &ops);
    assert_eq!(want, 0x0100_0000);
    for wave64 in [false, true] {
        let mut insns: Vec<Vec<u32>> = inputs.iter().enumerate().map(|(k, &x)| mov(1 + k as u8, x)).collect();
        insns.extend(ops.iter().cloned());
        insns.extend([mov(6, OUT as u32), mov(7, (OUT >> 32) as u32), vec![0xdc70_8000, 0x007d_0006]]);
        let lanes = if wave64 { 64 } else { 32 };
        let opts = ShaderOptions { stage: ShaderStage::Compute, wave64, workgroup_size: [lanes, 1, 1], target: nvidia(), ..ShaderOptions::default() };
        let compiled = translate_gfx10_to_spirv(&program(&insns), &opts).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        assert_eq!(stored(&compiled.words, &[]), want, "wave64 {wave64}");
    }
}

#[cfg(feature = "op-tally")]
#[test]
fn a_multiplys_words_are_told_apart_by_the_helper_that_wrote_them() {
    use super::super::op_tally;
    let tally = |target: Target| {
        op_tally::start();
        module(&[0x3fc0_0000, 0x0080_0000], 1, &[op("v_mul_f32", 2, Mods::default())], true, target);
        op_tally::take()
    };
    let software = tally(nvidia());
    for helper in ["source flush", "settle", "result flush", op_tally::OP] {
        assert!(software.get(&("v_mul_f32", helper)).is_some_and(|&n| n > 0), "{helper}: {software:?}");
    }
    assert!(!software.keys().any(|(op, helper)| op.starts_with("global_") && *helper != op_tally::OP), "{software:?}");
    let declared = tally(Target { flushes_f32_denormals: true, ..nvidia() });
    assert!(declared.keys().all(|(_, helper)| *helper == op_tally::OP), "{declared:?}");
    assert!(declared[&("v_mul_f32", op_tally::OP)] > 0);
    assert!(software.keys().any(|(op, _)| *op == op_tally::OUTSIDE));
}
