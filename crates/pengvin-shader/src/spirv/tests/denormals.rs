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
pub(super) fn nvidia() -> Target {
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

fn module_in(inputs: &[u32], first: u8, ops: &[Vec<u32>], target: Target, wave64: bool) -> Vec<u32> {
    let words = unvalidated_module_in(inputs, first, ops, true, target, wave64);
    assert_spirv_valid(&words_to_bytes(&words));
    words
}

pub(super) fn unvalidated_module(inputs: &[u32], first: u8, ops: &[Vec<u32>], loaded: bool, target: Target) -> Vec<u32> {
    unvalidated_module_in(inputs, first, ops, loaded, target, false)
}

fn unvalidated_module_in(inputs: &[u32], first: u8, ops: &[Vec<u32>], loaded: bool, target: Target, wave64: bool) -> Vec<u32> {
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
    let lanes = if wave64 { 64 } else { 32 };
    let opts = ShaderOptions { stage: ShaderStage::Compute, wave64, workgroup_size: [lanes, 1, 1], target, ..ShaderOptions::default() };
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
fn the_double_single_logarithm_is_within_an_ulp_of_the_f64_form() {
    double_single_logarithm_matches(0x40, 1, 104_729 * 16, 1_500);
}

fn double_single_logarithm_matches(around_one: u32, near_step: usize, spread_step: usize, more_than: usize) {
    let ops = [op("v_log_f32", 1, Mods::default())];
    let words = module(&[0], 1, &ops, true, nvidia());
    let near_one = (0x3f80_0000 - around_one..0x3f80_0000 + around_one).step_by(near_step);
    let spread = (0x0080_0000..0x7f80_0000).step_by(spread_step);
    let double_rounded = (1..255).map(|e| e << 23 | 0x0e_c4c1);
    let roots = [
        0x3f35_04f2,
        0x3f35_04f3,
        0x3f35_04f4,
        0x3fb5_04f2,
        0x3fb5_04f3,
        0x3fb5_04f4,
        0x7f7f_ffff,
        0x0080_0000,
        // Near-midpoint normals where f32 double-single differs from f64 by 1 ULP.
        0x00b3_31e6,
        0x00b8_25ad,
    ];
    let mut wrong = Vec::new();
    let mut n = 0;
    for x in near_one.chain(spread).chain(double_rounded).chain(roots) {
        n += 1;
        let (got, want) = (stored(&words, &[x]), log2_in_f64(x));
        let ulps = (got as i32).wrapping_sub(want as i32).unsigned_abs();
        if ulps > 1 && !(got & 0x7fff_ffff == 0 && want & 0x7fff_ffff == 0) {
            wrong.push(format!("{x:#010x}: translated {got:#010x}, f64 form {want:#010x} ({ulps} ulp)"));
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
    // Each followed by exp mrt0 v2, v3, v2, v3 done vm. A pair the driver interpolates writes the
    // interpolated input twice, and the flush of that one value is computed once. p1 or p2 alone
    // is worked out per vertex: it flushes its coordinate, its result and, for p2, the accumulator.
    const P1: u32 = 0xc808_0000; // v_interp_p1_f32 v2, v0, attr0.x
    const P2: u32 = 0xc809_0001; // v_interp_p2_f32 v2, v1, attr0.x
    for (interp, per_vertex, want) in [(&[P1, P2][..], false, 1), (&[P1], true, 2), (&[P2], true, 3)] {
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
        // Non-zero FastTwoSum `err` term (large |c| canceling near -FLT_MIN).
        [0x3f80_0001, 0x00ff_ffff, 0x8080_0001],
        // c = +-FLT_MIN with scaled product within half an f32 ulp of -+2^-52 (locks `c_is_four`).
        [0x927f_ffff, 0x1280_0001, 0x0080_0000],
        [0x127f_ffff, 0x1280_0001, 0x8080_0000],
        // Zero factor paired with 2^127 (`!ok`, must not leak poison through `OpSelect`).
        [0x7f00_0000, 0x0000_0000, 0x0080_0000],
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
    // v_fma_mix_f32 with f32 sources joins a group the same way.
    let mix = |d: u8, s: u8| assemble("v_fma_mix_f32", Some(Arg::V(d)), &[Arg::V(s), Arg::V(s + 1), Arg::V(s + 2)], Mods::default()).unwrap();
    let ops = vec![mix(20, 11), mix(0, 8), mix(21, 11)];
    let words = module(&[0; 6], 8, &ops, true, nvidia());
    for (k, row) in rows.iter().enumerate() {
        let next = rows[(k + 1) % rows.len()];
        let inputs = [row[0], row[1], row[2], next[0], next[1], next[2]];
        let (got, want) = (stored(&words, &inputs), model(&inputs, 8, &ops));
        if got != want {
            wrong.push(format!("{row:08x?} as v_fma_mix_f32: translated {got:#010x}, interpreter {want:#010x}"));
        }
    }
    // Scaling 2^64 overflows. Keep both results live so only the sibling settles.
    let inputs = [0x5f80_0000, 0x9e80_0000, 0x3f00_0000, 0x3f7f_ffff, 0x0080_0000, 0];
    let xor = assemble("v_xor_b32", Some(Arg::V(0)), &[Arg::V(0), Arg::V(20)], Mods::default()).unwrap();
    agrees("grouped overflow", &inputs, 8, &[fma(0, 8), fma(20, 11), xor], nvidia());
    // A group still open when exec changes: its results were written to every lane, and the
    // decision has to reach every lane too, not only the lanes exec has on when the group closes.
    let save_exec = assemble("s_mov_b32", Some(Arg::S(10)), &[Arg::S(126)], Mods::default()).unwrap();
    let restore_exec = assemble("s_mov_b32", Some(Arg::S(126)), &[Arg::S(10)], Mods::default()).unwrap();
    // v_cmpx_gt_u32 exec, 8, v11: v11 is 0xffffffff, so exec goes to 0
    let ops = vec![save_exec.clone(), fma(0, 8), vec![0x7da8_1688], restore_exec.clone()];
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
    // A group of masked writes, inside a lane region that takes no branch: lane 0 off keeps its
    // old v0, and lane 0 on takes the settled value.
    // v_cmpx_gt_u32 exec, 8, v11: on where v11 is below 8
    let ops = vec![save_exec.clone(), vec![0x7da8_1688], fma(0, 8), fma(20, 8), restore_exec.clone()];
    let words = module(&[0; 4], 8, &ops, true, nvidia());
    for row in &rows {
        for lane in [0, u32::MAX] {
            let inputs = [row[0], row[1], row[2], lane];
            let (got, want) = (stored(&words, &inputs), model(&inputs, 8, &ops));
            if got != want {
                wrong.push(format!(
                    "{row:08x?} in a lane region, v11 {lane:#x}: translated {got:#010x}, interpreter {want:#010x}"
                ));
            }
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
fn op_tally_tells_a_multiplys_words_apart_by_the_helper_that_wrote_them() {
    use super::super::op_tally;
    let tally = |target: Target| {
        op_tally::start();
        unvalidated_module(&[0x3fc0_0000, 0x0080_0000], 1, &[op("v_mul_f32", 2, Mods::default())], true, target);
        op_tally::take()
    };
    let software = tally(nvidia());
    for helper in ["source flush", "settle", op_tally::OP] {
        assert!(software.get(&("v_mul_f32", helper)).is_some_and(|c| c.instructions > 0), "{helper}: {software:?}");
    }
    // The settled product is the flushed one: no flush of its own follows. A sum's result does flush.
    assert!(!software.contains_key(&("v_mul_f32", "result flush")), "{software:?}");
    let sum = {
        op_tally::start();
        unvalidated_module(&[0x3fc0_0000, 0x0080_0000], 1, &[op("v_add_f32", 2, Mods::default())], true, nvidia());
        op_tally::take()
    };
    assert!(sum.get(&("v_add_f32", "result flush")).is_some_and(|c| c.instructions > 0), "{sum:?}");
    assert!(!software.keys().any(|(op, helper)| op.starts_with("global_") && *helper != op_tally::OP), "{software:?}");
    let declared = tally(Target { flushes_f32_denormals: true, ..nvidia() });
    assert!(declared.keys().all(|(_, helper)| *helper == op_tally::OP), "{declared:?}");
    assert!(declared[&("v_mul_f32", op_tally::OP)].instructions > 0);
    assert!(software.keys().any(|(op, _)| *op == op_tally::OUTSIDE));
}

fn collect_wrong(wrong: &mut Vec<String>, what: &str, inputs: &[u32], got: u32, want: u32) {
    let same = got == want || f32::from_bits(got).is_nan() && f32::from_bits(want).is_nan();
    if !same {
        wrong.push(format!("{what} {inputs:08x?}: translated {got:#010x}, interpreter {want:#010x}"));
    }
}

#[test]
fn a_region_of_five_to_eight_masked_writes_keeps_the_lanes_that_are_off() {
    let save_exec = assemble("s_mov_b32", Some(Arg::S(10)), &[Arg::S(126)], Mods::default()).unwrap();
    let restore_exec = assemble("s_mov_b32", Some(Arg::S(126)), &[Arg::S(10)], Mods::default()).unwrap();
    let two = |name: &str, d: u8, a: u8, b: u8| assemble(name, Some(Arg::V(d)), &[Arg::V(a), Arg::V(b)], Mods::default()).unwrap();
    let fma = |d: u8, s: u8| assemble("v_fma_f32", Some(Arg::V(d)), &[Arg::V(s), Arg::V(s + 1), Arg::V(s + 2)], Mods::default()).unwrap();
    let mut wrong = Vec::new();
    for writes in 5..=8usize {
        let mut ops: Vec<Vec<u32>> = (0..8u8).map(|r| mov(r, 0x1111_1111 * (u32::from(r) + 1))).collect();
        ops.push(save_exec.clone());
        // v_cmpx_gt_u32 exec, 8, v11: on where v11 is below 8
        ops.push(vec![0x7da8_1688]);
        let region = [
            two("v_add_f32", 0, 8, 9),
            two("v_mul_f32", 1, 8, 9),
            fma(2, 8),
            two("v_sub_f32", 3, 9, 10),
            two("v_xor_b32", 4, 8, 10),
            fma(5, 8),
            two("v_max_f32", 6, 8, 10),
            two("v_add_nc_u32", 7, 9, 10),
        ];
        ops.extend(region[..writes].iter().cloned());
        ops.push(restore_exec.clone());
        ops.push(mov(13, 3));
        // every written register folded into v0, rotated so none cancels another
        for r in 1..8u8 {
            ops.push(assemble("v_mul_lo_u32", Some(Arg::V(12)), &[Arg::V(r), Arg::V(13)], Mods::default()).unwrap());
            ops.push(two("v_add_nc_u32", 0, 0, 12));
            ops.push(two("v_add_nc_u32", 13, 13, 13));
        }
        let words = module(&[0; 4], 8, &ops, true, nvidia());
        for row in [[0x8b00_0000u32, 0x1974_70ea, 0x8080_0000], [0x3f80_0000, 0x4000_0000, 0x4040_0000], [0x0080_0000, 0x3f00_0000, 0x0000_0001], [0x7fc0_0000, 0x0000_0000, 0x7f80_0000]] {
            for lane in [0, u32::MAX] {
                let inputs = [row[0], row[1], row[2], lane];
                collect_wrong(&mut wrong, &format!("{writes} writes, v11 {lane:#x}"), &inputs, stored(&words, &inputs), model(&inputs, 8, &ops));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn products_by_every_class_of_constant_agree_with_the_interpreter() {
    let constants = [
        0x0000_0001, 0x007f_ffff, 0x0080_0000, 0x0080_0001, 0x00ff_ffff, 0x0100_0000, 0x0d80_0000, 0x3380_0000, 0x3400_0000,
        0x3dcc_cccd, 0x3eff_ffff, 0x3f00_0000, 0x3f00_0001, 0x3f7f_ffff, 0x3f80_0000, 0x3f80_0001, 0x3fff_ffff, 0x4000_0000, 0x7f7f_ffff, 0x7f80_0000, 0x7f80_0001, 0x7fc0_0000, 0,
    ];
    let mut wrong = Vec::new();
    let mut rows = 0;
    for k in constants.into_iter().flat_map(|k| [k, k | 0x8000_0000]) {
        let by_constant = [
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Lit(k)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::Lit(k), Arg::V(1)], Mods::default()).unwrap(),
            assemble("v_mul_legacy_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Lit(k)], Mods::default()).unwrap(),
        ];
        let mag = f32::from_bits(k & 0x7fff_ffff);
        let across = if mag > 0.0 && mag.is_finite() { (f32::MIN_POSITIVE / mag).to_bits().clamp(0x0080_0008, 0x7f7f_fff0) } else { 0x0080_0008 };
        let factors: Vec<u32> = (across - 8..=across + 8)
            .chain([0, 1, 2, 0x007f_ffff, 0x0080_0000, 0x0080_0001, 0x00ff_ffff, 0x0100_0000, 0x3f7f_ffff, 0x3f80_0000, 0x3f80_0001, 0x7f7f_ffff, 0x7f80_0000, 0x7f80_0001, 0x7fc0_0000])
            .flat_map(|x| [x, x | 0x8000_0000])
            .collect();
        for (n, code) in by_constant.iter().enumerate() {
            let ops = std::slice::from_ref(code);
            for loaded in [true, false] {
                if !loaded && n != 0 {
                    continue;
                }
                let words = if loaded { module(&[0], 1, ops, true, nvidia()) } else { Vec::new() };
                for &x in &factors {
                    let want = model(&[x], 1, ops);
                    // The evaluator leaves legacy multiplication by a NaN undefined.
                    if n == 2 && (x & 0x7fff_ffff > 0x7f80_0000 || k & 0x7fff_ffff > 0x7f80_0000) {
                        continue;
                    }
                    let got = if loaded { stored(&words, &[x]) } else { stored(&module(&[x], 1, ops, false, nvidia()), &[x]) };
                    rows += 1;
                    collect_wrong(&mut wrong, &format!("form {n} loaded {loaded} k {k:#010x}"), &[x], got, want);
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {rows} wrong:\n{}", wrong.len(), wrong[..wrong.len().min(40)].join("\n"));
}

#[test]
fn product_chains_through_constants_agree_with_the_interpreter() {
    // a product by |k| >= 1 is taken as flushed with no flush emitted; what reads it next must agree
    let mut wrong = Vec::new();
    let mul = |d: u8, s: u8, k: u32| assemble("v_mul_f32", Some(Arg::V(d)), &[Arg::V(s), Arg::Lit(k)], Mods::default()).unwrap();
    let add = |d: u8, s: u8, k: u32| assemble("v_add_f32", Some(Arg::V(d)), &[Arg::V(s), Arg::Lit(k)], Mods::default()).unwrap();
    let chains: Vec<Vec<Vec<u32>>> = vec![
        vec![mul(2, 1, 0x4000_0000), mul(0, 2, 0x3f00_0000)],
        vec![mul(2, 1, 0x3f00_0000), mul(0, 2, 0x4000_0000)],
        vec![mul(2, 1, 0x3f80_0000), add(0, 2, 0x8080_0000)],
        vec![add(2, 1, 0x0c80_0000), mul(0, 2, 0x3f80_0000)],
        vec![add(2, 1, 0x8c80_0000), add(0, 2, 0x0c80_0000)],
        vec![mul(2, 1, 0x4040_0000), assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::V(2)], Mods::default()).unwrap()],
        vec![add(2, 1, 0x0c80_0000), assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::V(1)], Mods::default()).unwrap()],
    ];
    let xs: Vec<u32> = [0u32, 1, 0x007f_ffff, 0x0080_0000, 0x0080_0001, 0x00ff_ffff, 0x0100_0000, 0x0100_0001, 0x0c00_0000, 0x0c7f_ffff, 0x0c80_0000, 0x0c80_0001, 0x1fff_ffff, 0x2000_0000, 0x3f80_0000, 0x7f7f_ffff, 0x7f80_0000, 0x7fc0_0000]
        .into_iter()
        .flat_map(|x| [x, x | 0x8000_0000])
        .collect();
    for ops in &chains {
        let words = module(&[0], 1, ops, true, nvidia());
        for &x in &xs {
            collect_wrong(&mut wrong, "chain", &[x], stored(&words, &[x]), model(&[x], 1, ops));
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn a_fused_sum_with_a_constant_addend_of_2_to_the_minus_76_or_more_is_not_flushed() {
    // A split sum adds a settled product, a float like any other: its bound is the sum's, 2^-102.
    let cases = [
        ("v_fmaak_f32", 0x1980_0000, 0),
        ("v_fmaak_f32", 0x9980_0000, 0),
        ("v_fmaak_f32", 0x3f80_0000, 0),
        ("v_fmaak_f32", 0x197f_ffff, 1),
        ("v_madak_f32", 0x0c80_0000, 0),
        ("v_madak_f32", 0x3f80_0000, 0),
        ("v_madak_f32", 0x0c7f_ffff, 1),
    ];
    for (name, c, flushed) in cases {
        let (_, first, code) = three_sources(name, [0, 0, c]);
        let ops = [code];
        let words = module(&[0, 0], first, &ops, true, nvidia());
        let settles = usize::from(name == "v_madak_f32");
        assert_eq!(flushes(&words), 2 + settles + flushed, "{name} with {c:#010x}");
        // Products that cancel the addend to within their last bits.
        let root = (f32::from_bits(c & 0x7fff_ffff).sqrt()).to_bits();
        for a in root - 2..=root + 2 {
            for b in (root - 2..=root + 2).flat_map(|b| [b, b | 0x8000_0000]) {
                assert_same(name, &[a, b, c], true, stored(&words, &[a, b]), model(&[a, b], first, &ops));
            }
        }
    }
}

#[test]
fn sums_with_constants_at_the_bound_agree_with_the_interpreter() {
    let mut wrong = Vec::new();
    let constants = [0x0c80_0000u32, 0x0c80_0001, 0x0cff_ffff, 0x0d00_0000, 0x1000_0000, 0x7f7f_ffff, 0x7f80_0000, 0x7fc0_0000, 0, 1, 0x007f_ffff, 0x0c7f_ffff, 0x0c00_0000, 0x0080_0000];
    for k in constants.into_iter().flat_map(|k| [k, k | 0x8000_0000]) {
        for name in ["v_add_f32", "v_sub_f32", "v_subrev_f32"] {
            for constant_first in [false, true] {
                let args = if constant_first { [Arg::Lit(k), Arg::V(1)] } else { [Arg::V(1), Arg::Lit(k)] };
                let ops = [assemble(name, Some(Arg::V(0)), &args, Mods::default()).unwrap()];
                let words = module(&[0], 1, &ops, true, nvidia());
                let near = (k & 0x7fff_ffff).clamp(0x0080_0010, 0x7f7f_ffe0);
                let others: Vec<u32> = (near - 12..=near + 12)
                    // the other operand's exponent one and two below the constant's, and the least floats
                    .chain((near - 0x0080_0000).max(0x0080_000c) - 12..=(near - 0x0080_0000).max(0x0080_000c) + 12)
                    .chain([0, 1, 0x007f_ffff, 0x0080_0000, 0x0080_0001, 0x0080_0002, 0x00ff_ffff, 0x0100_0000, 0x0bff_ffff, 0x0c00_0000, 0x0c00_0001, 0x0c7f_ffff, 0x0c80_0000, 0x7f7f_ffff, 0x7f80_0000, 0x7fc0_0000])
                    .flat_map(|x| [x, x | 0x8000_0000])
                    .collect();
                for x in others {
                    let want = model(&[x], 1, &ops);
                    collect_wrong(&mut wrong, &format!("{name} constant first {constant_first} k {k:#010x}"), &[x], stored(&words, &[x]), want);
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong[..wrong.len().min(40)].join("\n"));
}

#[test]
fn fused_sums_with_a_constant_addend_cancelling_across_exponents_agree() {
    let mut wrong = Vec::new();
    let mut seed = 0x1234_5678_9abc_def1_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for (name, c) in [("v_fmaak_f32", 0x1980_0000u32), ("v_fmaak_f32", 0x9980_0001), ("v_fmaak_f32", 0x19ff_ffff), ("v_madak_f32", 0x0c80_0000), ("v_madak_f32", 0x8c80_0001), ("v_fmaak_f32", 0x2000_0000)] {
        let (_, first, code) = three_sources(name, [0, 0, c]);
        let ops = [code];
        let words = module(&[0, 0], first, &ops, true, nvidia());
        let target = f64::from(f32::from_bits(c & 0x7fff_ffff));
        for _ in 0..600 {
            // a over every exponent that leaves b a float; b the quotient, some ulps off
            let ea = 1 + (next() % 254) as u32;
            let a = ea << 23 | (next() as u32 & 0x7f_ffff & if next() % 3 == 0 { 0 } else { !0 });
            let b = (target / f64::from(f32::from_bits(a))) as f32;
            if !b.is_finite() || b.to_bits() < 0x0080_0010 {
                continue;
            }
            let b = (b.to_bits() as i64 + (next() % 9) as i64 - 4) as u32;
            for (a, b) in [(a, b), (a | 0x8000_0000, b), (a, b | 0x8000_0000)] {
                collect_wrong(&mut wrong, &format!("{name} c {c:#010x}"), &[a, b], stored(&words, &[a, b]), model(&[a, b], first, &ops));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong[..wrong.len().min(40)].join("\n"));
}

#[test]
fn a_masked_group_closes_with_the_lanes_of_its_sites_after_exec_changed() {
    let fma = |d: u8, s: u8| assemble("v_fma_f32", Some(Arg::V(d)), &[Arg::V(s), Arg::V(s + 1), Arg::V(s + 2)], Mods::default()).unwrap();
    let mix = |d: u8, s: u8| assemble("v_fma_mix_f32", Some(Arg::V(d)), &[Arg::V(s), Arg::V(s + 1), Arg::V(s + 2)], Mods::default()).unwrap();
    let save_exec = assemble("s_mov_b32", Some(Arg::S(10)), &[Arg::S(126)], Mods::default()).unwrap();
    let restore_exec = assemble("s_mov_b32", Some(Arg::S(126)), &[Arg::S(10)], Mods::default()).unwrap();
    // v_cmpx_gt_u32 exec, 8, v11: on where v11 is below 8; v_cmpx_lt_u32 exec, 8, v11: then off there
    let (on_below_8, off_below_8) = (vec![0x7da8_1688u32], vec![0x7da2_1688u32]);
    // rows whose fused sum is at FLT_MIN and whose exact sum is below it, and one above
    let rows = [[0x8b00_0000u32, 0x1974_70ea, 0x8080_0000], [0x9bbc_78cc, 0x1659_00b9, 0x0080_0000], [0x3f80_0000, 0x0080_0000, 0x0000_0000], [0x3f7f_ffff, 0x0080_0000, 0x0000_0000]];
    let mut wrong = Vec::new();
    // NVIDIA in wave32 and wave64, and a host off NVIDIA that flushes in software too (there the
    // lane region branches, so its sites are not masked)
    let elsewhere = Target { nvidia_shapes: false, ..nvidia() };
    for (target, wave64) in [(nvidia(), false), (nvidia(), true), (elsewhere, false)] {
        for site in [fma(0, 8), mix(0, 8)] {
            let ops = vec![mov(0, 0x1234_5678), save_exec.clone(), on_below_8.clone(), site.clone(), off_below_8.clone(), restore_exec.clone()];
            let words = module_in(&[0; 4], 8, &ops, target, wave64);
            for row in rows {
                for lane in [0, u32::MAX] {
                    let inputs = [row[0], row[1], row[2], lane];
                    let want = model(&inputs, 8, &ops);
                    let what = format!("wave64 {wave64}, shapes {}, v11 {lane:#x}", target.nvidia_shapes);
                    collect_wrong(&mut wrong, &what, &inputs, stored(&words, &inputs), want);
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn repeated_masked_fused_writes_keep_their_values_across_the_branch_threshold() {
    let fma = |d: u8, s: u8| assemble("v_fma_f32", Some(Arg::V(d)), &[Arg::V(s), Arg::V(s + 1), Arg::V(s + 2)], Mods::default()).unwrap();
    let save_exec = assemble("s_mov_b32", Some(Arg::S(10)), &[Arg::S(126)], Mods::default()).unwrap();
    let restore_exec = assemble("s_mov_b32", Some(Arg::S(126)), &[Arg::S(10)], Mods::default()).unwrap();
    let rows = [[0x8b00_0000u32, 0x1974_70ea, 0x8080_0000], [0x9bbc_78cc, 0x1659_00b9, 0x0080_0000], [0x3f80_0000, 0x0080_0000, 0], [0x3f7f_ffff, 0x0080_0000, 0], [0x0080_0000, 0x3f00_0000, 0x0080_0000]];
    let mut wrong = Vec::new();
    for writes in [16usize, 17] {
        // v_cmpx_gt_u32 exec, 8, v11: on where v11 is below 8
        let mut ops = vec![save_exec.clone(), vec![0x7da8_1688]];
        ops.extend((0..writes).map(|_| fma(0, 8)));
        ops.push(restore_exec.clone());
        let words = module(&[0; 4], 8, &ops, true, nvidia());
        for row in rows {
            for lane in [0, u32::MAX] {
                let inputs = [row[0], row[1], row[2], lane];
                collect_wrong(&mut wrong, &format!("{writes} writes, v11 {lane:#x}"), &inputs, stored(&words, &inputs), model(&inputs, 8, &ops));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn fused_tiny_uses_scaled_f32_without_u64_and_matches_double_tie_boundaries() {
    let fma = [assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2), Arg::V(3)], Mods::default()).unwrap()];
    let words = module(&[0, 0, 0], 1, &fma, true, nvidia());
    // Inspect the fused_tiny helper body and assert it emits no 64-bit integer type ops.
    let insts = spirv_insts(&words);
    let u64_tys: Vec<u32> = insts
        .iter()
        .filter(|&&(op, a)| op == OP_TYPE_INT && a[1] == 64)
        .map(|&(_, a)| a[0])
        .collect();
    let fused_tiny_id = insts
        .iter()
        .find_map(|&(op, a)| {
            if op != OP_NAME || a.len() < 2 {
                return None;
            }
            let bytes: Vec<u8> = a[1..].iter().flat_map(|w| w.to_le_bytes()).take_while(|&b| b != 0).collect();
            (bytes == b"fused_tiny").then_some(a[0])
        })
        .expect("fused_tiny helper present");
    let mut in_fn = false;
    let mut u64_ops = 0usize;
    for &(op, a) in &insts {
        if op == OP_FUNCTION && a[1] == fused_tiny_id {
            in_fn = true;
        } else if in_fn && op == OP_FUNCTION_END {
            break;
        } else if in_fn && !a.is_empty() && u64_tys.contains(&a[0]) {
            u64_ops += 1;
        }
    }
    assert_eq!(u64_ops, 0, "fused_tiny should not emit 64-bit integer ops");
    // Boundary rows exercising every branch of `fused_tiny`:
    // - c = FLT_MIN + 2^-149 where a*b + c lies within 2^-180 below +FLT_MIN (rounds to FLT_MIN in f64)
    // - c = +-FLT_MIN where a*b lies right on/past -+2^-180 (including half-ulp bias around -2^-52)
    // - c = 0 where a*b is just below and at +-FLT_MIN
    // - non-zero FastTwoSum `err` term and `!ok` zero-factor overflow guard
    let rows: &[[u32; 3]] = &[
        [0x9a00_0b4c, 0x1a7f_e96a, 0x0080_0001],
        [0x1a00_0b4c, 0x1a7f_e96a, 0x8080_0001],
        [0x9a00_0b4d, 0x1a7f_e968, 0x0080_0001],
        [0x9a00_0b4e, 0x1a7f_e966, 0x0080_0001],
        [0x9a00_0b60, 0x1a7f_e942, 0x0080_0001],
        [0x9280_0000, 0x1280_0000, 0x0080_0000], // a*b = -2^-180 -> tie to even FLT_MIN
        [0x9280_0001, 0x1280_0000, 0x0080_0000], // a*b < -2^-180 -> tiny (+0.0)
        [0x1280_0000, 0x1280_0000, 0x8080_0000], // a*b = +2^-180 -> tie to even -FLT_MIN
        [0x1280_0001, 0x1280_0000, 0x8080_0000], // a*b > +2^-180 -> tiny (-0.0)
        [0x927f_ffff, 0x1280_0001, 0x0080_0000], // c = +FLT_MIN, within 0.5 f32 ulp of -2^-52 -> +0
        [0x127f_ffff, 0x1280_0001, 0x8080_0000], // c = -FLT_MIN, within 0.5 f32 ulp of +2^-52 -> -0
        [0x3f7f_ffff, 0x0080_0000, 0x0000_0000],
        [0x3f80_0000, 0x0080_0000, 0x0000_0000],
        [0x3f80_0001, 0x00ff_ffff, 0x8080_0001], // non-zero FastTwoSum `err` term
        [0x7f00_0000, 0x0000_0000, 0x0080_0000], // zero factor with 2^127 (`!ok`, no Inf poison)
    ];
    let mut wrong = Vec::new();
    for &inputs in rows {
        let got = stored(&words, &inputs);
        let want = model(&inputs, 1, &fma);
        let same = got == want || f32::from_bits(got).is_nan() && f32::from_bits(want).is_nan();
        if !same {
            wrong.push(format!("fused_tiny boundary {inputs:08x?}: translated {got:#010x}, interpreter {want:#010x}"));
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
    // Non-NVIDIA software-flush targets keep the integer `u64` fallback (no GLSL FMA assumption).
    let non_nv = Target { nvidia_shapes: false, ..nvidia() };
    let non_nv_words = module(&[0, 0, 0], 1, &fma, true, non_nv);
    let non_nv_insts = spirv_insts(&non_nv_words);
    let non_nv_u64_tys: Vec<u32> = non_nv_insts
        .iter()
        .filter(|&&(op, a)| op == OP_TYPE_INT && a.len() == 3 && a[1] == 64 && a[2] == 0)
        .map(|&(_, a)| a[0])
        .collect();
    let non_nv_fn = non_nv_insts
        .iter()
        .find_map(|&(op, a)| {
            if op != OP_NAME || a.len() < 2 {
                return None;
            }
            let bytes: Vec<u8> = a[1..].iter().flat_map(|w| w.to_le_bytes()).take_while(|&b| b != 0).collect();
            (bytes == b"fused_tiny").then_some(a[0])
        })
        .expect("fused_tiny helper present on non-NVIDIA software-flush target");
    let mut in_non_nv = false;
    let mut non_nv_u64_ops = 0usize;
    for &(op, a) in &non_nv_insts {
        if op == OP_FUNCTION && a[1] == non_nv_fn {
            in_non_nv = true;
        } else if in_non_nv && op == OP_FUNCTION_END {
            break;
        } else if in_non_nv && !a.is_empty() && non_nv_u64_tys.contains(&a[0]) {
            non_nv_u64_ops += 1;
        }
    }
    assert!(non_nv_u64_ops > 0, "non-NVIDIA software-flush target should keep u64 fused_tiny fallback");
}

#[test]
fn fp_clean_prunes_redundant_flushes_and_fused_tiny_while_preserving_exactness() {
    let has_fused_tiny_call = |words: &[u32]| {
        let insts = spirv_insts(words);
        let Some(fid) = insts.iter().find_map(|&(op, a)| {
            if op != OP_NAME || a.len() < 2 {
                return None;
            }
            let bytes: Vec<u8> = a[1..].iter().flat_map(|w| w.to_le_bytes()).take_while(|&b| b != 0).collect();
            (bytes == b"fused_tiny").then_some(a[0])
        }) else {
            return false;
        };
        insts.iter().any(|&(op, a)| op == OP_FUNCTION_CALL && a.get(2) == Some(&fid))
    };

    // 1. Backward FP_NoFltMinObs: fma into a dead temp v4 read only by v_cvt_f16_f32 cannot distinguish
    // ±FLT_MIN from ±0.0, whereas writing v_cvt_f16_f32 back into v0 preserves upper 16 bits of v0 so
    // soundness must keep fused_tiny there.
    let cvt_chain = [
        assemble("v_fma_f32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2), Arg::V(3)], Mods::default()).unwrap(),
        assemble("v_cvt_f16_f32", Some(Arg::V(0)), &[Arg::V(4)], Mods::default()).unwrap(),
    ];
    let cvt_words = module(&[0, 0, 0], 1, &cvt_chain, true, nvidia());
    assert!(!has_fused_tiny_call(&cvt_words), "FP_NoFltMinObs should skip fused_tiny before v_cvt_f16_f32");
    for inputs in [
        [0x9380_0000u32, 0x1380_0000, 0x0080_0000],
        [0x9380_0001, 0x1380_0000, 0x0080_0000],
        [0x0000_0001, 0x3f80_0000, 0x8000_0000],
        [0x3f80_0000, 0x4000_0000, 0xbf80_0000],
    ] {
        assert_eq!(stored(&cvt_words, &inputs), model(&inputs, 1, &cvt_chain), "cvt chain {inputs:08x?}");
    }
    let partial16_alias = [
        assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2), Arg::V(3)], Mods::default()).unwrap(),
        assemble("v_cvt_f16_f32", Some(Arg::V(0)), &[Arg::V(0)], Mods::default()).unwrap(),
    ];
    let alias_words = module(&[0, 0, 0], 1, &partial16_alias, true, nvidia());
    assert!(has_fused_tiny_call(&alias_words), "partial 16-bit write into v0 preserves upper 16 bits so fused_tiny must stay");

    // 2. Exact-grid constant factor (2.0) and c == 0.0 both skip fused_tiny while staying bit-exact.
    let grid_fma = [
        assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Lit(0x4000_0000), Arg::V(2)], Mods::default()).unwrap(),
    ];
    let grid_words = module(&[0, 0], 1, &grid_fma, true, nvidia());
    assert!(!has_fused_tiny_call(&grid_words), "exact-grid constant factor should skip fused_tiny");
    for inputs in [
        [0x0080_0000u32, 0x8080_0000],
        [0x0000_0001, 0x0080_0000],
        [0x3f00_0000, 0xbf00_0000],
    ] {
        assert_eq!(stored(&grid_words, &inputs), model(&inputs, 1, &grid_fma), "grid fma {inputs:08x?}");
    }

    let zero_c_fma = [
        assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2), Arg::Lit(0x0000_0000)], Mods::default()).unwrap(),
    ];
    let zero_c_words = module(&[0, 0], 1, &zero_c_fma, true, nvidia());
    assert!(!has_fused_tiny_call(&zero_c_words), "c == 0.0 should settle branchlessly without fused_tiny");
    for inputs in [
        [0x3f7f_ffffu32, 0x0080_0000],
        [0x3f80_0000, 0x0080_0000],
        [0xbf7f_ffff, 0x0080_0000],
    ] {
        assert_eq!(stored(&zero_c_words, &inputs), model(&inputs, 1, &zero_c_fma), "zero-c fma {inputs:08x?}");
    }

    // 3. Subnormal literal operand flushes to signed zero on input, so v_add_f32(-subnorm, -0.0)
    // must keep its zero sign instead of treating the subnormal literal as a nonzero addend.
    let subnorm_add = [
        assemble("v_add_f32", Some(Arg::V(2)), &[Arg::V(1), Arg::V(1)], Mods::default()).unwrap(),
        assemble("v_add_f32", Some(Arg::V(0)), &[Arg::Lit(0x8000_0001), Arg::V(2)], Mods::default()).unwrap(),
    ];
    let subnorm_words = module(&[0], 1, &subnorm_add, true, nvidia());
    let inputs = [0x8000_0000u32];
    assert_eq!(
        stored(&subnorm_words, &inputs),
        model(&inputs, 1, &subnorm_add),
        "subnormal literal add must preserve -0.0 sign"
    );
}

#[test]
fn fp_clean_soundness_guards_exec_sdwa_omod_legacy_mul_and_exitless_loop() {
    // 1. `omod = 3` (halving) before `v_cvt_f16_f32`: `-FLT_MIN` tie (`0xbf7f_ffff * 0x0080_0000`)
    // settles to `-0.0` which `omod` canonicalizes to `+0.0` (`0x0000` in f16), whereas skipping
    // settlement leaves `-FLT_MIN` which halves to `-0.0` (`0x8000` in f16).
    let omod3_cvt = [
        assemble(
            "v_mul_f32",
            Some(Arg::V(4)),
            &[Arg::V(1), Arg::V(2)],
            Mods { omod: 3, ..Mods::default() },
        )
        .unwrap(),
        assemble("v_cvt_f16_f32", Some(Arg::V(0)), &[Arg::V(4)], Mods::default()).unwrap(),
    ];
    let omod3_words = module(&[0, 0], 1, &omod3_cvt, true, nvidia());
    let omod3_in = [0xbf7f_ffffu32, 0x0080_0000];
    assert_eq!(
        stored(&omod3_words, &omod3_in),
        model(&omod3_in, 1, &omod3_cvt),
        "omod=3 tie before v_cvt_f16_f32 must canonicalize -0.0 to +0.0"
    );

    // 2. `v_mul_legacy_f32` with `0.5`: settled `-0.0 * 0.5 = +0.0` under legacy zero rule,
    // whereas unsettled `-FLT_MIN * 0.5` settles to `-0.0`.
    let legacy_mul = [
        assemble("v_mul_f32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        assemble(
            "v_mul_legacy_f32",
            Some(Arg::V(0)),
            &[Arg::Lit(0x3f00_0000), Arg::V(4)],
            Mods::default(),
        )
        .unwrap(),
    ];
    let legacy_words = module(&[0, 0], 1, &legacy_mul, true, nvidia());
    let legacy_in = [0xbf7f_ffffu32, 0x0080_0000];
    assert_eq!(
        stored(&legacy_words, &legacy_in),
        model(&legacy_in, 1, &legacy_mul),
        "v_mul_legacy_f32(0.5, -0.0) must keep +0.0 instead of dropping upstream settlement"
    );

    // 3. SDWA source select (`BYTE_0`) on a clean normal (`0x3f80_0001`) extracts a subnormal
    // (`0x0000_0001`), so `v_mov_b32_sdwa` must NOT mark its destination clean. Multiplying by
    // `2^126` (`0x7e80_0000`) scales an unflushed `0x0000_0001` to `2^-23` (`0x3400_0000`) instead
    // of `0.0`, so a missed input flush visibly fails.
    let sdwa_extract = [
        assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0x3f80_0001)], Mods::default()).unwrap(),
        // v_mov_b32_sdwa v5, v4 dst_sel:DWORD(6) src0_sel:BYTE_0(0)
        vec![0x7E00_0000 | (5 << 17) | (1 << 9) | 0xF9, (6 << 8) | 4],
        assemble(
            "v_mul_f32",
            Some(Arg::V(0)),
            &[Arg::V(5), Arg::Lit(0x7e80_0000)],
            Mods::default(),
        )
        .unwrap(),
    ];
    let sdwa_words = module(&[], 1, &sdwa_extract, true, nvidia());
    assert_eq!(
        stored(&sdwa_words, &[]),
        model(&[], 1, &sdwa_extract),
        "SDWA BYTE_0 extract from a normal must not mark dst clean"
    );

    // 4. `dst_no_zero_sign` + `clamp`: verify `fp_clean::analyze` marks `dst_no_zero_sign` before
    // `v_cvt_i32_f32`, rejects `s_andn2_saveexec_b32` / `s_or_saveexec_b32` EXEC expansion, and
    // preserves settlement when a reachable exitless loop observes the register.
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        vgprs: 8,
        target: nvidia(),
        ..ShaderOptions::default()
    };
    let analyze = |words: &[u32]| {
        let bytes = words_to_bytes(words);
        let cfg = super::super::cfg::Cfg::build(&bytes, false, 0).unwrap();
        let rq = super::super::rayquery::Plan::default();
        let exec_in = super::super::execflow::analyze(&cfg, false, false, true, &rq);
        let clean = super::super::fp_clean::analyze(&cfg, &exec_in, &opts, false, &rq, false);
        (cfg, clean)
    };

    // 4a. Expanding `s_andn2_saveexec_b32` and `s_or_saveexec_b32` must clear `act_v` cleanliness
    // written under partial EXEC (not preserve it across newly activated lanes).
    for saveexec in ["s_andn2_saveexec_b32", "s_or_saveexec_b32"] {
        let mut w = Vec::new();
        w.extend(assemble("v_cmpx_gt_u32", None, &[Arg::Lit(16), Arg::V(0)], Mods::default()).unwrap());
        w.extend(assemble("v_add_f32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap());
        w.extend(assemble(saveexec, Some(Arg::S(4)), &[Arg::Code(193)], Mods::default()).unwrap());
        let use_off = w.len() * 4;
        w.extend(assemble("v_add_f32", Some(Arg::V(0)), &[Arg::V(4), Arg::Code(128)], Mods::default()).unwrap());
        w.push(0xBF81_0000); // s_endpgm
        let (_cfg, clean) = analyze(&w);
        assert!(
            !clean.src_is_clean(use_off, 0),
            "{saveexec} can activate previously inactive lanes, so v4 must not stay clean"
        );
    }

    // 4b. Exitless loop `A -> B -> {End, C -> C}` where `A` and `B` are distinct CFG blocks
    // (split by `s_branch 0`) and `C` reads `v4`: `A`'s `v_fma_f32` must NOT be marked
    // `dst_no_flt_min` or `dst_no_zero_sign`.
    let mut loop_w = Vec::new();
    let fma_off = loop_w.len() * 4;
    loop_w.extend(
        assemble("v_fma_f32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2), Arg::V(3)], Mods::default())
            .unwrap(),
    );
    loop_w.push(0xBF82_0000); // s_branch 0 -> end block A, start block B
    // Block B: s_cbranch_scc1 +3 -> skip C (3 words) to s_endpgm; fallthrough -> C (exitless loop).
    loop_w.push(0xBF85_0003);
    // Block C (3 words): global_store_dword v[6:7], v4, off (2 words) + s_branch -3 (back to C)
    loop_w.extend([0xDC70_8000, 0x007D_0406]);
    loop_w.push(0xBF82_FFFD); // s_branch -3 -> self-loop C
    // Block End:
    loop_w.push(0xBF81_0000); // s_endpgm
    let (loop_cfg, loop_clean) = analyze(&loop_w);
    assert!(loop_cfg.blocks.len() >= 4, "expected distinct A, B, C, End blocks");
    assert!(
        !loop_clean.dst_no_flt_min(fma_off) && !loop_clean.dst_no_zero_sign(fma_off),
        "reachable exitless loop storing v4 must block backward settlement pruning in predecessor"
    );

    // 4d. `v_readfirstlane_b32` reads lane 0 when `EXEC == 0`, so a VGPR clean only on active
    // lanes (`act_v`) must NOT mark the destination SGPR clean.
    let rfl_exec0 = [
        assemble("s_mov_b32", Some(Arg::S(126)), &[Arg::Code(128)], Mods::default()).unwrap(),
        assemble("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit(0x3f80_0000)], Mods::default()).unwrap(),
        assemble("v_readfirstlane_b32", Some(Arg::S(4)), &[Arg::V(1)], Mods::default()).unwrap(),
        assemble("s_mov_b32", Some(Arg::S(126)), &[Arg::Code(193)], Mods::default()).unwrap(),
        assemble(
            "v_mul_f32",
            Some(Arg::V(0)),
            &[Arg::S(4), Arg::Lit(0x3f00_0000)],
            Mods::default(),
        )
        .unwrap(),
    ];
    let mut rfl_w = Vec::new();
    for insn in &rfl_exec0[..4] {
        rfl_w.extend_from_slice(insn);
    }
    let rfl_mul_off = rfl_w.len() * 4;
    rfl_w.extend_from_slice(&rfl_exec0[4]);
    rfl_w.push(0xBF81_0000);
    let (_rfl_cfg, rfl_clean) = analyze(&rfl_w);
    assert!(
        !rfl_clean.src_is_clean(rfl_mul_off, 0),
        "v_readfirstlane_b32 under EXEC=0 reads lane 0 and must not mark SGPR clean from act_v"
    );
    let rfl_words = module(&[0], 1, &rfl_exec0, true, nvidia());
    // Constant factor 0x7e80_0000 (2^126 >= 1) needs no result flush once the source is flushed,
    // so exactly the source flush on s4 must remain.
    assert_eq!(
        flushes(&rfl_words),
        1,
        "v_mul_f32 reading v_readfirstlane_b32 under EXEC=0 must still emit the source flush"
    );

    // 4c. `dst_no_zero_sign` is set before `v_cvt_i32_f32` and `v_add_f32 clamp` stays exact.
    let clamp_cvt = [
        assemble(
            "v_add_f32",
            Some(Arg::V(4)),
            &[Arg::V(1), Arg::V(2)],
            Mods { clamp: true, ..Mods::default() },
        )
        .unwrap(),
        assemble("v_cvt_i32_f32", Some(Arg::V(0)), &[Arg::V(4)], Mods::default()).unwrap(),
    ];
    let clamp_words = module(&[0, 0], 1, &clamp_cvt, true, nvidia());
    for inputs in [
        [0x8000_0000u32, 0x8000_0000],
        [0x8080_0000, 0x0000_0000],
        [0x3f80_0000, 0x3f80_0000],
        [0x7fc0_0000, 0x0000_0000],
    ] {
        assert_eq!(stored(&clamp_words, &inputs), model(&inputs, 1, &clamp_cvt), "clamp cvt {inputs:08x?}");
    }
    let mut nzs_w = Vec::new();
    let add_off = nzs_w.len() * 4;
    nzs_w.extend(assemble("v_add_f32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap());
    nzs_w.extend(assemble("v_cvt_i32_f32", Some(Arg::V(0)), &[Arg::V(4)], Mods::default()).unwrap());
    nzs_w.push(0xBF81_0000);
    let (_cfg, nzs_clean) = analyze(&nzs_w);
    assert!(
        nzs_clean.dst_no_zero_sign(add_off),
        "v_cvt_i32_f32 consumer should grant dst_no_zero_sign"
    );
}

#[test]
fn log2_and_turns_helpers_avoid_wide_integer_arithmetic() {
    let ops = [
        op("v_log_f32", 1, Mods::default()),
        op("v_sin_f32", 1, Mods::default()),
    ];
    let words = module(&[0], 1, &ops, true, nvidia());
    let insts = spirv_insts(&words);
    let u64_tys: Vec<u32> = insts
        .iter()
        .filter(|&&(op, a)| op == OP_TYPE_INT && a[1] == 64)
        .map(|&(_, a)| a[0])
        .collect();
    let find_fn = |want: &[u8]| {
        insts
            .iter()
            .find_map(|&(op, a)| {
                if op != OP_NAME || a.len() < 2 {
                    return None;
                }
                let bytes: Vec<u8> = a[1..].iter().flat_map(|w| w.to_le_bytes()).take_while(|&b| b != 0).collect();
                (bytes == want).then_some(a[0])
            })
            .expect("helper function present")
    };
    let (log2_id, turns_id) = (find_fn(b"log2"), find_fn(b"turns"));
    let mut cur = 0u32;
    let (mut log2_u64, mut turns_wide_int) = (0usize, 0usize);
    for &(op, a) in &insts {
        if op == OP_FUNCTION {
            cur = a[1];
        } else if op == OP_FUNCTION_END {
            cur = 0;
        } else if cur == log2_id && !a.is_empty() && u64_tys.contains(&a[0]) {
            log2_u64 += 1;
        } else if cur == turns_id
            && matches!(op, OP_U_MUL_EXTENDED | OP_S_MUL_EXTENDED | OP_I_ADD_CARRY | OP_I_SUB_BORROW)
        {
            turns_wide_int += 1;
        }
    }
    assert_eq!(log2_u64, 0, "log2 helper should not emit 64-bit integer ops");
    assert_eq!(turns_wide_int, 0, "turns helper should not emit 128-bit carry/mul_extended ops");
}

#[test]
fn turns_sin_and_cos_stay_subnormal_free_across_small_exponents() {
    for name in ["v_sin_f32", "v_cos_f32"] {
        let code = [op(name, 1, Mods::default())];
        let words = module(&[0], 1, &code, true, nvidia());
        let mut samples = vec![
            0x0000_0000u32,
            0x8000_0000,
            0x0080_0000,
            0x00ff_ffff,
            0x1cf9_abe0,
            0x2500_0000,
            0x31ff_ffff,
            0x3200_0000,
            0x3200_0001,
            0x3e80_0000, // 0.25
            0x3e7f_ffff,
            0x3e80_0001,
            0x3f00_0000, // 0.5
        ];
        // Sweep every biased exponent 1..=130 across positive/negative and varied mantissas.
        for exp in 1u32..=130 {
            for mant in [0x0000_0000u32, 0x0000_0001, 0x003a_5c7e, 0x007f_ffff] {
                let bits = (exp << 23) | mant;
                samples.push(bits);
                samples.push(bits | 0x8000_0000);
            }
        }
        for bits in samples {
            let got = stored(&words, &[bits]);
            let want = model(&[bits], 1, &code);
            assert_eq!(got, want, "{name}({bits:#010x}): got {got:#010x}, want {want:#010x}");
        }
    }
}

#[test]
fn turns_half_matches_interpreter_under_f16_rtz() {
    // When a module declares 16-bit `RoundingModeRTZ`, `v_sin_f16` / `v_cos_f16` must still round
    // to nearest-even inside `turns` so the caller's `OpFConvert` to `f16` does not truncate
    // (e.g. `v_cos_f16(0x028c)` must stay `0x3c00`, not `0x3bff`).
    let rtz_target = Target {
        rounds_halves_toward_zero: true,
        turns: false,
        ..nvidia()
    };
    let mut samples: Vec<u16> = vec![
        0x0000, 0x8000, 0x0001, 0x0002, 0x028c, 0x03ff, 0x0400, 0x0401,
        0x2e00, 0x3000, 0x3400, 0x3800, 0x3bff, 0x3c00, 0x7bff,
        0x8001, 0x828c, 0xb400, 0xb800, 0xbc00,
    ];
    for bits in (0u16..0x7c00).step_by(97) {
        samples.push(bits);
        samples.push(bits | 0x8000);
    }
    for name in ["v_sin_f16", "v_cos_f16"] {
        // Pair with `v_add_f16` under `float_mode = 0xCC` (RTZ for f16/f64) so `rounding::execution`
        // declares 16-bit `RoundingModeRTZ` on the module.
        let ops = [
            assemble(name, Some(Arg::V(0)), &[Arg::V(1)], Mods::default()).unwrap(),
            assemble("v_add_f16", Some(Arg::V(2)), &[Arg::V(1), Arg::V(1)], Mods::default()).unwrap(),
        ];
        let mut insns = vec![
            mov(3, IN as u32),
            mov(4, (IN >> 32) as u32),
            vec![0xdc30_8000, 0x017d_0003], // global_load_dword v1, v[3:4], off
        ];
        insns.extend(ops.iter().cloned());
        insns.extend([
            mov(3, OUT as u32),
            mov(4, (OUT >> 32) as u32),
            vec![0xdc70_8000, 0x007d_0003], // global_store_dword v[3:4], v0, off
        ]);
        let compiled = translate_gfx10_to_spirv(
            &program(&insns),
            &ShaderOptions {
                stage: ShaderStage::Compute,
                wave64: false,
                workgroup_size: [32, 1, 1],
                float_mode: 0xCC,
                target: rtz_target,
                strip_custom_ext_for_validation: true,
                ..ShaderOptions::default()
            },
        )
        .unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        assert!(
            spirv_insts(&compiled.words)
                .iter()
                .any(|&(op, a)| op == OP_EXECUTION_MODE && a[1] == EXEC_MODE_ROUNDING_MODE_RTZ && a[2] == 16),
            "{name} test module must declare 16-bit RoundingModeRTZ"
        );
        let mut wrong = Vec::new();
        for &x in &samples {
            let u = u32::from(x);
            let got = stored(&compiled.words, &[u]) & 0xffff;
            let want = model(&[u], 1, &ops) & 0xffff;
            if got != want {
                wrong.push(format!("{name}({x:#06x}): translated {got:#06x}, interpreter {want:#06x}"));
            }
        }
        assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong[..wrong.len().min(20)].join("\n"));
    }
}

fn has_helper_fn(words: &[u32], name: &[u8]) -> bool {
    spirv_insts(words).iter().any(|&(op, a)| {
        if op != OP_NAME || a.len() < 2 {
            return false;
        }
        let bytes: Vec<u8> = a[1..]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .take_while(|&b| b != 0)
            .collect();
        bytes == name
    })
}

#[test]
fn const_f32_modifiers_fold_into_constants_and_skip_fused_settle() {
    // Negating `1.0` (`-1.0`) or taking `abs` of `-1.0` (`+1.0`) must fold into `OpConstant f32`
    // so `fused_unsettled` sees `|c| >= 2^-76` and skips `fused_tiny` while matching the model.
    for name in ["v_fma_f32", "v_fma_mix_f32"] {
        for (label, src, mods) in [
            ("-1.0", Arg::Code(242), Mods { neg: 0b100, ..Mods::default() }),
            ("|-1.0|", Arg::Code(243), Mods { abs: 0b100, ..Mods::default() }),
        ] {
            let fma = assemble(
                name,
                Some(Arg::V(0)),
                &[Arg::V(1), Arg::V(2), src],
                mods,
            )
            .unwrap();
            let words = module(&[0, 0], 1, std::slice::from_ref(&fma), true, nvidia());
            assert!(
                !has_helper_fn(&words, b"fused_tiny"),
                "{name} with {label} addend should skip fused_tiny"
            );
            for inputs in [
                [0x3f7f_ffff, 0x0080_0000],
                [0x0080_0000, 0x0080_0000],
                [0x3f80_0000, 0x3f80_0000],
                [0x8000_0000, 0x0000_0001],
                [0x7f80_0000, 0x0000_0000],
            ] {
                let got = stored(&words, &inputs);
                let want = model(&inputs, 1, std::slice::from_ref(&fma));
                assert_eq!(got, want, "{name}({inputs:08x?}, {label}): got {got:#010x}, want {want:#010x}");
            }
        }
    }
}

#[test]
fn constant_products_settle_at_the_first_normal_product_without_fma() {
    let inputs = [
        0x0000_0000u32,
        0x8000_0000,
        0x0000_0001,
        0x807f_ffff,
        0x0080_0000,
        0x8080_0000,
        0x00ff_ffff,
        0x0100_0000,
        0x3f80_0000,
        0x7f80_0000,
        0x7fc0_0000,
    ];
    let has_fma_settle = |words: &[u32]| {
        spirv_insts(words)
            .iter()
            .any(|&(op, a)| op == OP_EXT_INST && a.len() >= 4 && a[3] == GLSL_FMA)
    };
    // Constants with `m == 0 || m >= 1.0` cannot turn any flushed `v1` into a subnormal product.
    for (label, src, mods) in [
        ("0.0", Arg::Code(128), Mods::default()),
        ("-0.0", Arg::Code(128), Mods { neg: 0b10, ..Mods::default() }),
        ("1.0", Arg::Code(242), Mods::default()),
        ("-1.0", Arg::Code(242), Mods { neg: 0b10, ..Mods::default() }),
        ("2.0", Arg::Code(244), Mods::default()),
        ("-2.0", Arg::Code(244), Mods { neg: 0b10, ..Mods::default() }),
        ("+Inf", Arg::Lit(0x7f80_0000), Mods::default()),
        ("NaN", Arg::Lit(0x7fc0_0000), Mods::default()),
    ] {
        let mul = assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), src], mods).unwrap();
        let words = module(&[0], 1, std::slice::from_ref(&mul), true, nvidia());
        assert!(!has_fma_settle(&words), "v_mul_f32 by {label} should skip settle_product");
        for &x in &inputs {
            let got = stored(&words, &[x]);
            let want = model(&[x], 1, std::slice::from_ref(&mul));
            let both_nan = f32::from_bits(got).is_nan() && f32::from_bits(want).is_nan();
            assert!(
                got == want || both_nan,
                "v_mul_f32({x:#010x}, {label}): got {got:#010x}, want {want:#010x}"
            );
        }
    }
    // For small factors the integer threshold must separate a product just below FLT_MIN
    // (even one rounding up to it) from the first normal product, for both signs.
    for (label, src, boundary) in [("0.5", Arg::Code(240), 0x0100_0000u32), ("1.0-ulp", Arg::Lit(0x3f7f_ffff), 0x0080_0001)] {
        let small_mul = assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), src], Mods::default()).unwrap();
        let words = module(&[0], 1, std::slice::from_ref(&small_mul), true, nvidia());
        assert!(!has_fma_settle(&words), "v_mul_f32 by {label} should use an integer threshold");
        assert!(spirv_insts(&words).iter().any(|&(op, a)| op == OP_CONSTANT && a.get(2) == Some(&boundary)));
        for x in [0x0080_0000, boundary - 1, boundary, boundary + 1].into_iter().flat_map(|x| [x, x | 0x8000_0000]) {
            assert_eq!(
                stored(&words, &[x]),
                model(&[x], 1, std::slice::from_ref(&small_mul)),
                "small_mul {label} {x:#010x}"
            );
        }
    }
}

#[test]
fn fused_unsettled_skips_zero_factor_and_zero_addend_with_unit_factor() {
    // Case 1: zero factor (`v1 * 0.0 + v2`) — product is exact ±0.0 or NaN, `v2` is flushed.
    let zero_factor = assemble(
        "v_fma_f32",
        Some(Arg::V(0)),
        &[Arg::V(1), Arg::Code(128), Arg::V(2)],
        Mods::default(),
    )
    .unwrap();
    let words = module(&[0, 0], 1, std::slice::from_ref(&zero_factor), true, nvidia());
    assert!(!has_helper_fn(&words, b"fused_tiny"), "zero factor should skip fused_tiny");
    for inputs in [
        [0x0080_0000, 0x0080_0000],
        [0x0000_0001, 0x0080_0000],
        [0x0000_0001, 0x8080_0000],
        [0x3f80_0000, 0x0000_0001],
        [0x7f80_0000, 0x0080_0000],
    ] {
        let got = stored(&words, &inputs);
        let want = model(&inputs, 1, std::slice::from_ref(&zero_factor));
        let both_nan = f32::from_bits(got).is_nan() && f32::from_bits(want).is_nan();
        assert!(got == want || both_nan, "zero_factor {inputs:08x?}: got {got:#010x}, want {want:#010x}");
    }

    // Case 2: zero addend (`±0.0`) with `|factor| >= 1.0`.
    for neg_c in [0u8, 0b100] {
        let unit_zero_c = assemble(
            "v_fma_f32",
            Some(Arg::V(0)),
            &[Arg::V(1), Arg::Code(244), Arg::Code(128)], // v1 * 2.0 + ±0.0
            Mods { neg: neg_c, ..Mods::default() },
        )
        .unwrap();
        let words = module(&[0], 1, std::slice::from_ref(&unit_zero_c), true, nvidia());
        assert!(
            !has_helper_fn(&words, b"fused_tiny"),
            "zero addend with |factor| >= 1.0 (neg={neg_c}) should skip fused_tiny"
        );
        for x in [0x0000_0000u32, 0x8000_0000, 0x0000_0001, 0x8000_0001, 0x0080_0000, 0x8080_0000] {
            assert_eq!(
                stored(&words, &[x]),
                model(&[x], 1, std::slice::from_ref(&unit_zero_c)),
                "unit_zero_c neg={neg_c} x={x:#010x}"
            );
        }
    }

    // Case 3: zero addend with `0.5` factor settles branchlessly via `settle_product_bits`
    // (no `fused_tiny` call) and still matches the interpreter at `0x00ff_ffff * 0.5`.
    let half_zero_c = assemble(
        "v_fma_f32",
        Some(Arg::V(0)),
        &[Arg::V(1), Arg::Code(240), Arg::Code(128)], // v1 * 0.5 + 0.0
        Mods::default(),
    )
    .unwrap();
    let words = module(&[0], 1, std::slice::from_ref(&half_zero_c), true, nvidia());
    assert!(!has_helper_fn(&words, b"fused_tiny"), "zero addend settles branchlessly without fused_tiny");
    assert_eq!(stored(&words, &[0x00ff_ffff]), model(&[0x00ff_ffff], 1, std::slice::from_ref(&half_zero_c)));

    // Case 4: non-zero non-constant addend with `0.5` factor MUST keep `fused_tiny`.
    let half_var_c = assemble(
        "v_fma_f32",
        Some(Arg::V(0)),
        &[Arg::V(1), Arg::Code(240), Arg::V(2)], // v1 * 0.5 + v2
        Mods::default(),
    )
    .unwrap();
    let words_var = module(&[0, 0], 1, std::slice::from_ref(&half_var_c), true, nvidia());
    assert!(has_helper_fn(&words_var, b"fused_tiny"), "non-zero variable addend with 0.5 factor must keep fused_tiny");
}

#[test]
fn fma_mix_f32_all_f16_skips_settle_and_mixed_joins_fused_group() {
    let merges = |words: &[u32]| {
        spirv_insts(words).iter().filter(|&&(op, _)| op == OP_SELECTION_MERGE).count()
    };
    let calls = |words: &[u32]| {
        spirv_insts(words).iter().filter(|&&(op, _)| op == OP_FUNCTION_CALL).count()
    };
    // All-f16 `v_fma_mix_f32` (`opsel_hi = 0b111`): exact sum is a multiple of 2^-48, never in
    // `(0, 2^-126)`, so it skips `fused_tiny` while still honoring `clamp`.
    for clamp in [false, true] {
        let mix_all_f16 = assemble(
            "v_fma_mix_f32",
            Some(Arg::V(0)),
            &[Arg::V(1), Arg::V(2), Arg::V(3)],
            Mods { opsel_hi: 0b111, clamp, ..Mods::default() },
        )
        .unwrap();
        let words = module(&[0, 0, 0], 1, std::slice::from_ref(&mix_all_f16), true, nvidia());
        assert!(
            !has_helper_fn(&words, b"fused_tiny"),
            "all-f16 v_fma_mix_f32 (clamp={clamp}) should skip fused_tiny"
        );
        for inputs in [
            [0x0001u32, 0x0001, 0x0000], // smallest f16 subnormal^2 = 2^-48
            [0x8001, 0x0001, 0x0000],    // negative 2^-48 (clamps to +0.0 when clamp=true)
            [0x8000, 0x3c00, 0x8000],    // -0.0 * 1.0 + -0.0 = -0.0 (clamps to +0.0 when clamp=true)
            [0x3c00, 0x3c00, 0xbc00],    // 1.0 * 1.0 - 1.0 = 0.0
            [0x0400, 0x0400, 0x8400],    // 2^-14 * 2^-14 - 2^-14
            [0x7c00, 0x3c00, 0x0000],    // +Inf
        ] {
            assert_eq!(
                stored(&words, &inputs),
                model(&inputs, 1, std::slice::from_ref(&mix_all_f16)),
                "all-f16 clamp={clamp} {inputs:04x?}"
            );
        }
    }

    // `opsel_hi = 0b011` (`f16 * f16 + f32`: source 2 is f32) MUST keep `fused_tiny`.
    let mix_src2_f32 = assemble(
        "v_fma_mix_f32",
        Some(Arg::V(0)),
        &[Arg::V(1), Arg::V(2), Arg::V(3)],
        Mods { opsel_hi: 0b011, ..Mods::default() },
    )
    .unwrap();
    let words_011 = module(&[0, 0, 0], 1, std::slice::from_ref(&mix_src2_f32), true, nvidia());
    assert!(
        has_helper_fn(&words_011, b"fused_tiny"),
        "v_fma_mix_f32 with opsel_hi=0b011 (f32 addend) must keep fused_tiny"
    );

    // Two independent mixed `v_fma_mix_f32` instructions (`opsel_hi = 0b001`: f16 * f32 + f32)
    // must join a single fused group (1 extra `OP_SELECTION_MERGE` over the bare harness, with 2
    // `fused_tiny` calls inside it) and match the interpreter under an asymmetric combine
    // (`2.0 * m1 + m2`, so swapped corrections produce `2*FLT_MIN` instead of `FLT_MIN`).
    let m1 = assemble(
        "v_fma_mix_f32",
        Some(Arg::V(0)),
        &[Arg::V(1), Arg::V(2), Arg::V(3)],
        Mods { opsel_hi: 0b001, ..Mods::default() },
    )
    .unwrap();
    let m2 = assemble(
        "v_fma_mix_f32",
        Some(Arg::V(4)),
        &[Arg::V(1), Arg::V(5), Arg::V(6)],
        Mods { opsel_hi: 0b001, ..Mods::default() },
    )
    .unwrap();
    let combine = assemble(
        "v_fma_f32",
        Some(Arg::V(0)),
        &[Arg::V(0), Arg::Code(244), Arg::V(4)], // 2.0 * m1 + m2
        Mods::default(),
    )
    .unwrap();
    let baseline = module(&[0; 6], 1, std::slice::from_ref(&combine), true, nvidia());
    let ops = [m1, m2, combine];
    let words = module(&[0; 6], 1, &ops, true, nvidia());
    assert_eq!(
        merges(&words) - merges(&baseline),
        1,
        "two independent mixed v_fma_mix_f32 should share one fused-group selection merge"
    );
    assert_eq!(calls(&words), 2, "fused group (2) should call fused_tiny twice (combine has exact integer factor 2.0)");
    // v1 = 0x3800 (f16 0.5):
    //   m1: 0.5 * 0x00ff_ffff + 0.0 -> below FLT_MIN (settles to +0.0)
    //   m2: 0.5 * 0x0100_0000 + 0.0 -> exact FLT_MIN (stays 0x0080_0000)
    //   2.0 * m1 + m2 = FLT_MIN (0x0080_0000); swapping m1/m2 would yield 2*FLT_MIN (0x0100_0000).
    let inputs = [0x3800u32, 0x00ff_ffff, 0x0000_0000, 0, 0x0100_0000, 0x0000_0000];
    let got = stored(&words, &inputs);
    let want = model(&inputs, 1, &ops);
    assert_eq!(want, 0x0080_0000);
    assert_eq!(got, want, "grouped mixed v_fma_mix_f32");

    // Clamped mixed `v_fma_mix_f32` (`opsel_hi = 0b000`, `clamp = true`) settles and clamps `-0.0 -> +0.0`.
    let clamped_mix = assemble(
        "v_fma_mix_f32",
        Some(Arg::V(0)),
        &[Arg::V(1), Arg::V(2), Arg::V(3)],
        Mods { clamp: true, ..Mods::default() },
    )
    .unwrap();
    let words = module(&[0, 0, 0], 1, std::slice::from_ref(&clamped_mix), true, nvidia());
    for inputs in [[0xbf7f_ffffu32, 0x0080_0000, 0x8000_0000], [0x3f80_0000, 0x4000_0000, 0]] {
        assert_eq!(
            stored(&words, &inputs),
            model(&inputs, 1, std::slice::from_ref(&clamped_mix)),
            "clamped mixed v_fma_mix_f32 {inputs:08x?}"
        );
    }
}
