use std::collections::HashMap;

use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
use crate::harness::asm::{Arg, Mods, assemble, program};
use crate::native::FLOAT_MODE;

use super::super::ops::{
    OP_BITWISE_AND, OP_BITWISE_OR, OP_BITWISE_XOR, OP_I_EQUAL, OP_SELECT, OP_SHIFT_LEFT_LOGICAL, OP_SHIFT_RIGHT_LOGICAL, OP_U_GREATER_THAN,
};
use super::super::{ShaderOptions, ShaderStage, Target, translate_gfx10_to_spirv};
use super::{assert_spirv_valid, eval_spirv_lane0_traced, spirv_ops};

const OUT: u64 = 0x2000_0000;
const FIRST: u8 = 8;

/// NVIDIA's facts: NaNs made canonical, `PackHalf2x16` not toward zero, no RTZ mode for halves.
fn canonical() -> Target {
    Target { keeps_nan_payloads: false, pack_half_not_rtz: true, rounds_halves_toward_zero: false, ..Target::default() }
}

fn conversions(name: &str, operands: usize, inputs: &[[u32; 2]], mods: Mods) -> Vec<Vec<u32>> {
    let mov = |dst: u8, value: u32| assemble("v_mov_b32", Some(Arg::V(dst)), &[Arg::Lit(value)], Mods::default()).unwrap();
    let mut words = Vec::new();
    for (k, &[x, y]) in inputs.iter().enumerate() {
        let dst = FIRST + k as u8;
        words.extend([mov(2, x), mov(3, y), mov(dst, 0)]);
        words.push(assemble(name, Some(Arg::V(dst)), &[Arg::V(2), Arg::V(3)][..operands], mods).unwrap());
    }
    words
}

fn interpreted(body: &[Vec<u32>], n: usize, float_mode: u8) -> Vec<u32> {
    struct Nothing;
    impl Host for Nothing {
        fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
            false
        }
    }
    let code = Program::new(&program(body), false).unwrap().starting(float_mode);
    let mut wave = Wave::new(0);
    wave.s[usize::from(EXEC)] = u32::MAX;
    let mut host = Nothing;
    let mut machine = Machine::new(&code, wave, &mut host);
    machine.run().unwrap();
    (0..n).map(|k| machine.wave.v[usize::from(FIRST) + k][0]).collect()
}

fn translated(body: &[Vec<u32>], n: usize, float_mode: u8, target: Target) -> Vec<Option<u32>> {
    let mut words = body.to_vec();
    words.push(assemble("v_mov_b32", Some(Arg::V(0)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap());
    words.push(assemble("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit(0)], Mods::default()).unwrap());
    for k in 0..n as u32 {
        // global_store_dword v[0:1], v(FIRST + k), off offset:4k
        words.push(vec![0xDC70_8000 | (4 * k), 0x007D_0000 | (u32::from(FIRST) + k) << 8]);
    }
    let options = ShaderOptions { stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1], float_mode, target, ..ShaderOptions::default() };
    let compiled = translate_gfx10_to_spirv(&program(&words), &options).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let mut mem: HashMap<u64, u32> = (0..n as u64).map(|k| (OUT + 4 * k, 0xdead_beef)).collect();
    let undefined = eval_spirv_lane0_traced(&compiled.words, &mut mem);
    (0..n as u64).map(|k| (!(0..4).any(|b| undefined.contains(&(OUT + 4 * k + b)))).then(|| mem[&(OUT + 4 * k)])).collect()
}

fn differences(name: &str, operands: usize, inputs: &[[u32; 2]], float_modes: &[u8], mods: &[Mods]) -> Vec<String> {
    let mut wrong = Vec::new();
    for (&float_mode, &mods) in float_modes.iter().flat_map(|m| mods.iter().map(move |d| (m, d))) {
        let body = conversions(name, operands, inputs, mods);
        let want = interpreted(&body, inputs.len(), float_mode);
        let got = translated(&body, inputs.len(), float_mode, canonical());
        for ((input, want), got) in inputs.iter().zip(want).zip(got) {
            let given = if operands == 1 { format!("{:#x}", input[0]) } else { format!("({:#x}, {:#x})", input[0], input[1]) };
            match got {
                None => wrong.push(format!("{name} {given} {mods:?} under mode {float_mode:#x} is the host's to pick, the interpreter {want:#x}")),
                Some(got) if got != want => wrong.push(format!("{name} {given} {mods:?} under mode {float_mode:#x} gives {got:#x}, the interpreter {want:#x}")),
                Some(_) => {}
            }
        }
    }
    wrong
}

#[test]
fn a_half_nan_widens_with_its_sign_and_payload() {
    let halves = [
        0x7e00, 0xfe00, 0x7fff, 0xffff, 0xff00, 0x7e01,
        0x7c01, 0xfc01, 0x7dff, 0xfdff,
        0x3c00, 0x8000, 0x0001, 0x7c00, 0xfc00, 0x7bff,
    ];
    let inputs: Vec<[u32; 2]> = halves.iter().map(|&h| [h, 0]).collect();
    // `omod` leaves NaNs unchanged. The evaluator has no 16-bit `FAbs`, so no abs here.
    let mods = [
        Mods::default(),
        Mods { neg: 1, ..Mods::default() },
        Mods { omod: 1, ..Mods::default() },
        Mods { omod: 2, ..Mods::default() },
        Mods { omod: 3, ..Mods::default() },
        Mods { neg: 1, omod: 1, ..Mods::default() },
    ];
    let wrong = differences("v_cvt_f32_f16", 1, &inputs, &[FLOAT_MODE], &mods);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn an_f32_nan_narrows_to_a_quiet_half_with_its_sign_and_payload() {
    let floats = [
        0x7fc0_0000, 0xffc0_0000, 0x7fff_ffff, 0xffff_ffff, 0xffc0_1fff,
        0x7f80_0001, 0xff80_0001, 0x7fa0_0000, 0xffa0_0000, 0x7fbf_ffff, 0x7f80_2000,
        0x3f80_0000, 0x8000_0000, 0x477f_e000, 0x3380_0000, 0x7f80_0000, 0xff80_0000,
    ];
    let inputs: Vec<[u32; 2]> = floats.iter().map(|&x| [x, 0]).collect();
    let mods = [Mods::default(), Mods { neg: 1, ..Mods::default() }, Mods { abs: 1, ..Mods::default() }];
    let wrong = differences("v_cvt_f16_f32", 1, &inputs, &[FLOAT_MODE, 0xCC], &mods);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_nan_packs_to_snorm_zero_beside_the_other_half() {
    let inputs = [
        [0x7fc0_0000, 0],
        [0xffff_ffff, 0],
        [0x7f80_0001, 0],
        [0xffa0_0000, 0],
        [0x7fc0_0000, 0x8000_0000],
        [0, 0x7fc0_0000],
        [0x3e80_0000, 0xffff_ffff],
        [0x7f80_0001, 0xbf80_0000],
        [0x4000_0000, 0x7fbf_ffff],
        [0xff80_0001, 0xffc0_0000],
        [0x3e80_0000, 0xbe80_0000],
        [0x4000_0000, 0xc000_0000],
    ];
    let wrong = differences("v_cvt_pknorm_i16_f32", 2, &inputs, &[FLOAT_MODE], &[Mods::default(), Mods { neg: 3, ..Mods::default() }]);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_half_converts_to_a_16_bit_integer_with_nan_zero_and_saturation() {
    let halves = [
        0x7e00, 0xfe00, 0x7c01, 0xfdff,
        0x7c00, 0xfc00, 0x7bff, 0xfbff,
        0x77ff, 0x7800, 0xf800, 0xf801, // 32752, 32768, -32768, -32784
        0x3e00, 0xbe00, 0x8001, 0x4500,
    ];
    let inputs: Vec<[u32; 2]> = halves.iter().map(|&h| [h, 0]).collect();
    for name in ["v_cvt_i16_f16", "v_cvt_u16_f16"] {
        let mut wrong = differences(name, 1, &inputs, &[FLOAT_MODE], &[Mods::default()]);
        // The evaluator leaves a negated NaN undefined, so neg gets the numbers alone.
        wrong.extend(differences(name, 1, &inputs[4..], &[FLOAT_MODE], &[Mods { neg: 1, ..Mods::default() }]));
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}

#[test]
fn a_half_converts_to_a_16_bit_norm_with_nan_zero_and_one_rounding() {
    let halves = [
        0x7e00, 0xfe00, 0x7c01, 0xfdff,
        0x7c00, 0xfc00, 0x3c00, 0xbc00, 0x3800, 0x3801, 0xb801, 0x3bff, 0x8001, 0x3555,
    ];
    let inputs: Vec<[u32; 2]> = halves.iter().map(|&h| [h, 0]).collect();
    for name in ["v_cvt_norm_i16_f16", "v_cvt_norm_u16_f16"] {
        let mut wrong = differences(name, 1, &inputs, &[FLOAT_MODE], &[Mods::default()]);
        wrong.extend(differences(name, 1, &inputs[4..], &[FLOAT_MODE], &[Mods { neg: 1, ..Mods::default() }]));
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
    // 1025/2048 * 65535 is just under 32799.5; rounded to f32 first it would give 32800.
    let body = conversions("v_cvt_norm_u16_f16", 1, &[[0x3801, 0]], Mods::default());
    assert_eq!(interpreted(&body, 1, FLOAT_MODE), [32799]);
}

#[test]
fn a_host_keeping_nan_payloads_converts_without_a_nan_test() {
    let count = |code: &[u8], target, ops: &[u32]| {
        let options = ShaderOptions { stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1], target, ..ShaderOptions::default() };
        let compiled = translate_gfx10_to_spirv(code, &options).unwrap();
        spirv_ops(&compiled.words).filter(|(op, _)| ops.contains(op)).count()
    };
    let picks = [OP_SELECT, OP_U_GREATER_THAN];
    let bit_ops = [OP_SELECT, OP_U_GREATER_THAN, OP_I_EQUAL, OP_BITWISE_AND, OP_BITWISE_OR, OP_BITWISE_XOR, OP_SHIFT_LEFT_LOGICAL, OP_SHIFT_RIGHT_LOGICAL];
    let plain = program(&conversions("v_mov_b32", 1, &[[0, 0]], Mods::default()));
    for (name, operands) in [("v_cvt_f32_f16", 1), ("v_cvt_f16_f32", 1), ("v_cvt_pknorm_i16_f32", 2)] {
        let code = program(&conversions(name, operands, &[[0, 0]], Mods::default()));
        for host in [Target::default(), canonical()] {
            let (keeps, canonicalizes) = (Target { keeps_nan_payloads: true, ..host }, Target { keeps_nan_payloads: false, ..host });
            assert_eq!(count(&code, keeps, &picks), count(&plain, keeps, &picks), "{name} for {keeps:?}");
            assert!(count(&code, canonicalizes, &bit_ops) > count(&code, keeps, &bit_ops), "{name} for {canonicalizes:?}");
        }
    }
}

#[test]
fn a_nan_packs_toward_zero_with_its_sign_and_payload_after_neg_and_abs() {
    let inputs = [
        [0x7fc0_0000, 0],
        [0x7f80_0001, 0x8000_0000],
        [0xffa0_0000, 0xffff_ffff],
        [0x3f80_0000, 0x7fbf_ffff],
        [0xff80_0001, 0x7fc0_1fff],
        [0x3e80_0000, 0xbe80_0000],
    ];
    let mods = [Mods::default(), Mods { neg: 1, abs: 2, ..Mods::default() }, Mods { neg: 3, abs: 3, ..Mods::default() }];
    let wrong = differences("v_cvt_pkrtz_f16_f32", 2, &inputs, &[FLOAT_MODE], &mods);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
