use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use crate::harness::asm::{Arg, Mods, assemble};

use super::super::cfg::{Cfg, collect_liveness_rw, inst_reads_scc, inst_writes_scc};
use super::super::ops::{self, *};
use super::super::wave64::{Wave64Plan, Wave64Vars};
use super::super::{
    ShaderOptions, ShaderStage, Target, Wave64,
    translate_gfx10_to_spirv, uniform_w64_census,
};
use super::{assert_spirv_valid, assert_spirv_valid_except, count_op, instructions, named_id, simt, spirv_ops, words_to_bytes};

const S_ENDPGM: u32 = 0xBF81_0000;

fn op(name: &str, dst: Option<Arg>, src: &[Arg]) -> Vec<u32> {
    assemble(name, dst, src, Mods::default()).unwrap_or_else(|| panic!("assemble {name}"))
}

#[test]
fn paired_mbcnt_shift_bounds_match_console_for_all_lanes() {
    use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
    struct Writable;
    impl Host for Writable {
        fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
            false
        }
        fn writable(&mut self, _: u64, _: usize) -> bool {
            true
        }
    }
    let mut words = Vec::new();
    words.extend(op("v_mov_b32", Some(Arg::V(0)), &[Arg::Lit(0)]));
    words.extend([0xD400_0000 | (0x365 << 16) | 4, 193 | (128 << 9)]); // mbcnt_lo v4, -1, 0
    words.extend([0xD400_0000 | (0x366 << 16) | 7, 193 | (128 << 9)]); // mbcnt_hi v7, -1, 0
    words.push(S_ENDPGM);
    let code = words_to_bytes(&words);

    let program = Program::new(&code, true).unwrap();
    let mut wave = Wave::new(0);
    wave.s[usize::from(EXEC)] = u32::MAX;
    wave.s[usize::from(EXEC) + 1] = u32::MAX;
    let mut host = Writable;
    let mut machine = Machine::new(&program, wave, &mut host);
    machine.run().unwrap();
    let low: Vec<u32> = (0..64).map(|lane| machine.wave.v[4][lane]).collect();
    let high: Vec<u32> = (0..64).map(|lane| machine.wave.v[7][lane]).collect();
    let expected_low: Vec<u32> = (0usize..64).map(|lane| lane.min(32) as u32).collect();
    let expected_high: Vec<u32> = (0usize..64)
        .map(|lane| lane.saturating_sub(32) as u32)
        .collect();
    assert_eq!(low, expected_low, "console mbcnt_lo semantics");
    assert_eq!(high, expected_high, "console mbcnt_hi semantics");

    let compiled = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [64, 1, 1],
            target: paired_target(),
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let mut constants = HashMap::new();
    let mut bitwise_and_inputs = HashMap::new();
    let mut shift_amounts = Vec::new();
    for (op, args) in spirv_ops(&compiled.words) {
        match op {
            OP_CONSTANT => { constants.insert(args[1], args[2]); }
            OP_SHIFT_LEFT_LOGICAL => shift_amounts.push(args[3]),
            OP_BITWISE_AND => { bitwise_and_inputs.insert(args[1], [args[2], args[3]]); }
            _ => {}
        }
    }
    assert!(
        !shift_amounts.is_empty(),
        "expected at least one bounded shift for the mbcnt instructions"
    );
    assert!(
        shift_amounts.iter().all(|id| {
            bitwise_and_inputs
                .get(id)
                .is_some_and(|inputs| inputs.iter().any(|input| constants.get(input) == Some(&31)))
        }),
        "every dynamic shift index is ANDed with constant 31"
    );
}

fn paired_target() -> Target {
    Target {
        wave64: Wave64::Paired,
        ..Target::default()
    }
}

fn count_cases(words: &[u32]) -> usize {
    spirv_ops(words)
        .filter(|(op, _)| *op == ops::OP_SWITCH)
        .map(|(_, args)| (args.len() - 2) / 2)
        .sum()
}

#[test]
fn paired_wave64_emulation_validates_single_multi_tail_and_ngg_mesh() {
    // Helper encodings (GFX10.3):
    // VOPC:    0x7C00_0000 | (op << 17) | (vsrc1 << 9) | src0
    // SOP1:    0xBE80_0000 | (sdst << 16) | (op << 8) | ssrc0
    // VOP1:    0x7E00_0000 | (vdst << 17) | (op << 9) | src0
    // VOP3:    w0 = 0xD400_0000 | (op << 16) | dst, w1 = src0 | (src1 << 9) | (src2 << 18)
    // DS:      w0 = 0xD800_0000 | (op << 18) | off16, w1 = addr | (data0 << 8) | (vdst << 24)
    let v_cmp_lt_u32_vcc_35_v0 = (0x7C00_0000u32 | (0xC1 << 17)) | (128 + 35); // 35 < v0
    let s_and_saveexec_b64_s6_vcc = 0xBE80_0000u32 | (6 << 16) | (0x24 << 8) | 106;
    let v_readfirstlane_s8_v0 = 0x7E00_0000u32 | (8 << 17) | (0x02 << 9) | 256;
    let v_readlane_s9_v0_40 = [
        0xD400_0000u32 | (0x360 << 16) | 9,
        256 | ((128 + 40) << 9),
    ];
    let v_writelane_v1_s8_45 = [
        0xD400_0000u32 | (0x361 << 16) | 1,
        8 | ((128 + 45) << 9),
    ];
    let v_mbcnt_lo_v2 = [
        0xD400_0000u32 | (0x365 << 16) | 2,
        193 | (128 << 9), // -1, 0
    ];
    let v_mbcnt_hi_v2 = [
        0xD400_0000u32 | (0x366 << 16) | 2,
        193 | ((256 + 2) << 9), // -1, v2
    ];
    let ds_swizzle_v3_v0 = [0xD800_0000u32 | (0x035 << 18) | 0x801B, (3 << 24)];
    let ds_bpermute_v4_v0_v1 = [0xD800_0000u32 | (0x0B3 << 18), (1 << 8) | (4 << 24)];
    let ds_permute_v5_v0_v1 = [0xD800_0000u32 | (0x0B2 << 18), (1 << 8) | (5 << 24)];
    let ds_append_v6 = [0xD800_0000u32 | (0x03E << 18), 6 << 24];
    let s_wqm_b64_s10_exec = 0xBE80_0000u32 | (10 << 16) | (0x0A << 8) | 126;

    let words = [
        v_cmp_lt_u32_vcc_35_v0,
        s_and_saveexec_b64_s6_vcc,
        v_readfirstlane_s8_v0,
        v_readlane_s9_v0_40[0],
        v_readlane_s9_v0_40[1],
        v_writelane_v1_s8_45[0],
        v_writelane_v1_s8_45[1],
        v_mbcnt_lo_v2[0],
        v_mbcnt_lo_v2[1],
        v_mbcnt_hi_v2[0],
        v_mbcnt_hi_v2[1],
        ds_swizzle_v3_v0[0],
        ds_swizzle_v3_v0[1],
        ds_bpermute_v4_v0_v1[0],
        ds_bpermute_v4_v0_v1[1],
        ds_permute_v5_v0_v1[0],
        ds_permute_v5_v0_v1[1],
        ds_append_v6[0],
        ds_append_v6[1],
        s_wqm_b64_s10_exec,
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);

    let decoded = crate::gfx10::decode(&code).unwrap();
    let names: Vec<&str> = decoded.iter().filter_map(|i| i.name()).collect();
    assert!(names.contains(&"v_cmp_lt_u32"), "{names:?}");
    assert!(names.contains(&"v_readfirstlane_b32"), "{names:?}");
    assert!(names.contains(&"v_readlane_b32"), "{names:?}");
    assert!(names.contains(&"v_writelane_b32"), "{names:?}");
    assert!(names.contains(&"v_mbcnt_hi_u32_b32"), "{names:?}");
    assert!(names.contains(&"ds_bpermute_b32"), "{names:?}");
    assert!(names.contains(&"ds_permute_b32"), "{names:?}");
    assert!(names.contains(&"ds_append"), "{names:?}");
    assert!(names.contains(&"s_wqm_b64"), "{names:?}");

    for (wg, dispatch_threads) in [
        ([64, 1, 1], false),
        ([128, 1, 1], false),
        ([96, 1, 1], false),
        ([48, 1, 1], false),
        ([128, 1, 1], true),
    ] {
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: wg,
            lds_bytes: 4096,
            dispatch_threads,
            target: paired_target(),
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
    }

    let mesh_opts = ShaderOptions {
        stage: ShaderStage::Mesh,
        wave64: true,
        workgroup_size: [128, 1, 1],
        lds_bytes: 4096,
        ngg_es_verts: 64,
        mesh_max_vertices: 128,
        mesh_max_primitives: 128,
        target: paired_target(),
        ..ShaderOptions::default()
    };
    let compiled_mesh = translate_gfx10_to_spirv(&code, &mesh_opts).unwrap();
    assert_spirv_valid(&compiled_mesh.as_bytes());
}

#[test]

fn paired_intra_region_ballot_raw_dependency_splits_region_and_validates() {
    // 1. `v_cndmask_b32` reading `vcc` as its mask operand stays in the same region and
    //    consumes the deferred per-lane bool directly without a redundant ballot.
    // 2. A non-mask consumer (`v_mov_b32 v2, vcc_lo`) MUST still break the region so the
    //    deferred ballot is materialized before being read.
    let words_mask = [
        0x7DA8_0088, // v_cmpx_gt_u32 exec, 8, v0 (partial EXEC)
        0x7D88_0084, // v_cmp_gt_u32 vcc, 4, v0
        0x0204_0903, // v_cndmask_b32 v2, v3, v4, vcc (VOP2 implicit vcc read)
        S_ENDPGM,
    ];
    let code_mask = words_to_bytes(&words_mask);
    let cfg_mask = super::super::cfg::Cfg::build(&code_mask, true, 0).unwrap();
    let plan_mask = super::super::execflow::plan_region(&cfg_mask.blocks[0].insts, 1, true, false, false, true, true).unwrap();
    assert_eq!(plan_mask.region, vec![1, 2], "v_cndmask_b32 reads pending mask bool directly");
    let compiled_mask = translate_gfx10_to_spirv(
        &code_mask,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [128, 1, 1],
            target: paired_target(),
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&compiled_mask.as_bytes());

    let words_data = [
        0x7DA8_0088, // v_cmpx_gt_u32 exec, 8, v0 (partial EXEC)
        0x7D88_0084, // v_cmp_gt_u32 vcc, 4, v0
        0x7E04_026A, // v_mov_b32 v2, vcc_lo (non-mask data read of vcc!)
        S_ENDPGM,
    ];
    let code_data = words_to_bytes(&words_data);
    let cfg_data = super::super::cfg::Cfg::build(&code_data, true, 0).unwrap();
    let plan_data = super::super::execflow::plan_region(&cfg_data.blocks[0].insts, 1, true, false, false, true, true).unwrap();
    assert_eq!(plan_data.region, vec![1], "non-mask read of vcc_lo must break region after v_cmp");
    let compiled_data = translate_gfx10_to_spirv(
        &code_data,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [128, 1, 1],
            target: paired_target(),
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&compiled_data.as_bytes());

    // Overlapping unaligned deferred ballot writes (`s[10:11]` then `s[11:12]`)
    //    invalidate `s[10:11]` as a pending mask pair, so a subsequent `v_cndmask_b32`
    //    reading `s[10:11]` MUST break the region instead of reading stale `sgpr[10:11]`.
    let words_overlap = [
        0x7DA8_0088, // 0: v_cmpx_gt_u32 exec, 8, v0 (partial EXEC)
        0xD4C4_000A, // 1: v_cmp_gt_u32 s[10:11], 4, v0
        (256 << 9) | 0x84,
        0xD4C4_000B, // 2: v_cmp_gt_u32 s[11:12], 5, v0 (clobbers s11!)
        (256 << 9) | 0x85,
        0xD501_0002, // 3: v_cndmask_b32 v2, v3, v4, s[10:11]
        (10 << 18) | (260 << 9) | 259,
        S_ENDPGM,
    ];
    let code_overlap = words_to_bytes(&words_overlap);
    let cfg_overlap = super::super::cfg::Cfg::build(&code_overlap, true, 0).unwrap();
    let plan_overlap =
        super::super::execflow::plan_region(&cfg_overlap.blocks[0].insts, 1, true, false, false, true, true).unwrap();
    assert_eq!(
        plan_overlap.region,
        vec![1, 2],
        "overlapping unaligned deferred ballot must break region before v_cndmask_b32"
    );
    let compiled_overlap = translate_gfx10_to_spirv(
        &code_overlap,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [128, 1, 1],
            target: paired_target(),
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&compiled_overlap.as_bytes());
}

#[test]
fn paired_single_wave_lds_emits_sync_and_validates() {
    let unsynced = [
        0xD834_0000, 0x0000_0100, // ds_write_b32 v0, v1
        0xD8D8_0000, 0x0200_0000, // ds_read_b32 v2, v0
        S_ENDPGM,
    ];
    let cfg_u = super::super::cfg::Cfg::build(&words_to_bytes(&unsynced), true, 0).unwrap();
    assert!(super::super::wave64::compute_lds_hazards(&cfg_u, true).0);
    let compiled_u = translate_gfx10_to_spirv(
        &words_to_bytes(&unsynced),
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [128, 1, 1],
            target: paired_target(),
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&compiled_u.as_bytes());

    let synced = [
        0xD834_0000, 0x0000_0100, // ds_write_b32 v0, v1
        0xBF8A_0000,              // s_barrier
        0xD8D8_0000, 0x0200_0000, // ds_read_b32 v2, v0
        S_ENDPGM,
    ];
    let cfg_s = super::super::cfg::Cfg::build(&words_to_bytes(&synced), true, 0).unwrap();
    assert!(!super::super::wave64::compute_lds_hazards(&cfg_s, true).0);
}

#[test]

fn paired_compute_split_branch_and_early_exit_s_barrier_use_coop_and_validate() {
    let words = [
        0x7DA8_0088, // v_cmpx_gt_u32 exec, 8, v0
        0xBF88_0001, // s_cbranch_execz +1 -> skip s_barrier to s_endpgm
        0xBF8A_0000, // s_barrier
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let compiled = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [128, 1, 1],
            target: paired_target(),
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&compiled.as_bytes());
}

#[test]

fn paired_coop_non_pure_readlane_validates() {
    // Wave64 compute shader with non-uniform barrier (`coop_barrier=true`) AND a non-pure
    // lane-spilled VGPR (`v_writelane_b32` + normal VGPR write + const-lane `v_readlane_b32`).
    // `saved` must not be loaded before `w64_shuffle`'s `coop_yield` switch-case split.
    let words = [
        // v_writelane_b32 v5, s0, 0  (VOP3 op=0x361, vdst=5, src0=s0(0), src1=inline 0(128))
        (0xD5u32 << 24) | (0x361u32 << 16) | 5,
        128u32 << 9,
        // v_mov_b32 v5, 1 (makes v5 non-pure lane reg)
        0x7E0A_0281,
        // v_readlane_b32 s4, v5, 0   (VOP3 op=0x360, sdst=4, src0=v5(261), src1=inline 0(128))
        (0xD5u32 << 24) | (0x360u32 << 16) | 4,
        261 | (128u32 << 9),
        // Non-uniform early exit bypassing s_barrier to activate coop_barrier
        0x7DA8_0088, // v_cmpx_gt_u32 exec, 8, v0
        0xBF88_0001, // s_cbranch_execz +1
        0xBF8A_0000, // s_barrier
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let compiled = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [128, 1, 1],
            target: paired_target(),
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&compiled.as_bytes());
}

#[test]
fn paired_coop_dispatch_threads_does_not_emit_uninit_sync_var() {
    // Wave64 compute shader with `dispatch_threads=true` and `coop_barrier=true` (> 1 wave).
    // Prologue `init_exec()` runs before `lower_coop_state_machine()` and must use a uniform
    // workgroup barrier rather than `w64_pair_sync`'s spin-loop on an uninitialized `sync_var`.
    let words = [
        0x7DA8_0088, // v_cmpx_gt_u32 exec, 8, v0
        0xBF88_0001, // s_cbranch_execz +1 -> skip s_barrier
        0xBF8A_0000, // s_barrier
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let compiled = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            dispatch_threads: true,
            workgroup_size: [128, 1, 1],
            target: paired_target(),
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    assert_eq!(
        count_op(&compiled.words, ops::OP_ATOMIC_I_ADD),
        0,
        "coop_barrier prologue must not fall back to w64_pair_sync atomic spin loop"
    );
}

#[test]
fn paired_coop_1024_threads_supports_32_warps() {
    let words = [
        0x7DA8_0088, // v_cmpx_gt_u32 exec, 8, v0
        0xBF88_0001, // s_cbranch_execz +1 -> skip s_barrier
        0xBF8A_0000, // s_barrier
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let cfg = super::super::cfg::Cfg::build(&code, true, 0).unwrap();
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        workgroup_size: [1024, 1, 1],
        target: paired_target(),
        ..ShaderOptions::default()
    };
    let lane_regs = super::super::execflow::lane_regs(&cfg, true);
    let rq = super::super::rayquery::Plan::default();
    let plan = super::super::wave64::Wave64Plan::analyze(&cfg, &opts, opts.workgroup_size, false, &lane_regs, &rq);
    assert!(plan.coop_barrier);
    assert_eq!(plan.num_warps, 32, "1024-thread workgroup must track all 32 warps");
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
}

#[test]
fn paired_has_nonuniform_barrier_detects_bypass_and_vcc() {
    // 1. Wave-divergent `s_cbranch_execz` bypasses B1 to land on B2:
    //    blk0 -> {blk1(B1), blk2(B2)}, blk1 -> blk2, blk2 -> End.
    let bypass_words = [
        0x7DA8_0088, // v_cmpx_gt_u32 exec, 8, v0
        0xBF88_0001, // s_cbranch_execz +1 -> skip B1 to B2
        0xBF8A_0000, // B1: s_barrier
        0xBF8A_0000, // B2: s_barrier
        S_ENDPGM,
    ];
    let cfg_b = super::super::cfg::Cfg::build(&words_to_bytes(&bypass_words), true, 0).unwrap();
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        workgroup_size: [128, 1, 1],
        target: paired_target(),
        ..ShaderOptions::default()
    };
    let lr_b = super::super::execflow::lane_regs(&cfg_b, true);
    let plan_b = super::super::wave64::Wave64Plan::analyze(&cfg_b, &opts, opts.workgroup_size, false, &lr_b, &super::super::rayquery::Plan::default());
    assert!(plan_b.coop_barrier, "execz bypassing B1 before B2 must activate coop_barrier");

    let vcc_words = [
        0x7D88_0088, // v_cmp_gt_u32 vcc, 8, v0
        0xBF86_0001, // s_cbranch_vccz +1 -> skip s_barrier
        0xBF8A_0000, // s_barrier
        S_ENDPGM,
    ];
    let cfg_v = super::super::cfg::Cfg::build(&words_to_bytes(&vcc_words), true, 0).unwrap();
    let lr_v = super::super::execflow::lane_regs(&cfg_v, true);
    let plan_v = super::super::wave64::Wave64Plan::analyze(&cfg_v, &opts, opts.workgroup_size, false, &lr_v, &super::super::rayquery::Plan::default());
    assert!(plan_v.coop_barrier, "vccz early-exit bypassing s_barrier must activate coop_barrier");
}

#[test]

fn paired_w64_local_half_waterfall_si_loop_and_xor_swap_validate() {
    let sop1 = |op: u32, d: u32, s0: u32| 0xBE80_0000 | (d << 16) | (op << 8) | s0;
    let sop2 = |op: u32, d: u32, s0: u32, s1: u32| {
        0x8000_0000 | (op << 23) | (d << 16) | (s1 << 8) | s0
    };
    let vop1 = |op: u32, d: u32, s0: u32| 0x7E00_0000 | (d << 17) | (op << 9) | s0;
    let vopc = |op: u32, s0: u32, v1: u32| 0x7C00_0000 | (op << 17) | (v1 << 9) | s0;
    let sopp = |op: u32, imm: i16| 0xBF80_0000 | (op << 16) | u32::from(imm as u16);

    let words: Vec<u32> = vec![
        // 0: s_mov_b64 s[6:7], exec (save full EXEC)
        sop1(0x04, 6, 126),
        // 1: s_mov_b32 s16, 10 (0x80 + 10 = 138)
        sop1(0x03, 16, 138),
        // 2: s_mov_b32 s18, 20 (0x80 + 20 = 148)
        sop1(0x03, 18, 148),
        // 3: v_mov_b32 v1, v0 (key = lid)
        vop1(0x01, 1, 256),
        // 4: v_mov_b32 v2, 0
        vop1(0x01, 2, 128),
        // 5: v_cmpx_lt_i32 exec, 31, v0 (Half 0 empty in Wave 0, Half 1 active!)
        vopc(0x91, 159, 0),
        // 6: s_mov_b64 s[8:9], exec
        sop1(0x04, 8, 126),
        // 7 (waterfall loop): v_readfirstlane_b32 s10, v1
        vop1(0x02, 10, 257),
        // 8: v_cmpx_eq_u32 exec, s10, v1
        vopc(0xD2, 10, 1),
        // 9: v_mov_b32 v2, s10
        vop1(0x01, 2, 10),
        // 10: s_andn2_wrexec_b64 s[8:9], s[8:9]
        sop1(0x3A, 8, 8),
        // 11: s_cbranch_scc1 -5 (-> word 7)
        sopp(0x05, -5),
        // 12: s_mov_b64 exec, s[6:7] (restore full EXEC)
        sop1(0x04, 126, 6),
        // 13: s_mov_b64 s[12:13], exec (SI_LOOP remaining mask)
        sop1(0x04, 12, 126),
        // 14: s_mov_b32 s14, 0 (loop counter)
        sop1(0x03, 14, 128),
        // 15: s_branch +1 (-> word 17, entering SI_LOOP header with latch at word 16)
        sopp(0x02, 1),
        // 16 (latch): s_mov_b64 exec, s[12:13]
        sop1(0x04, 126, 12),
        // 17 (SI_LOOP header): s_add_u32 s14, s14, 1
        sop2(0x00, 14, 14, 129),
        // 18: v_cmpx_lt_i32 exec, s14, v0
        vopc(0x91, 14, 0),
        // 19: v_mov_b32 v3, s14
        vop1(0x01, 3, 14),
        // 20: s_andn2_b64 s[12:13], s[12:13], exec (MaskPairNz { reg: 12 })
        sop2(0x15, 12, 12, 126),
        // 21: s_cbranch_scc1 -6 (-> word 16 latch)
        sopp(0x05, -6),
        // 22: s_mov_b64 exec, s[6:7] (restore full EXEC)
        sop1(0x04, 126, 6),
        // 23..26: interleaved s_xor_b32 swap s16 <-> s18 with intervening s_mov_b32 s20, 7
        sop2(0x12, 16, 16, 18),
        sop1(0x03, 20, 135),
        sop2(0x12, 18, 16, 18),
        sop2(0x12, 16, 16, 18),
        // 27: s_barrier (forces coop_barrier = true)
        sopp(0x0A, 0),
        // 28: s_endpgm
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let opts = ShaderOptions {
        stage: ShaderStage::Mesh,
        wave64: true,
        workgroup_size: [128, 1, 1],
        user_sgpr_count: 4,
        mesh_max_vertices: 128,
        mesh_max_primitives: 128,
        target: paired_target(),
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let switch_cases = count_cases(&compiled.words);
    // Only the single `s_barrier` should yield into the cooperative `OpSwitch` (2 cases: pre + post);
    // waterfall loop, SI_LOOP, and xor-swap must all be inlined into `w64_local_half`!
    assert!(
        switch_cases <= 3,
        "expected waterfall + SI_LOOP + xor-swap to inline via w64_local_half, got {switch_cases} switch cases"
    );
}

#[test]
fn paired_uniform_w64_plan_waterfall_address_carry_through_scc() {
    let sop1 = |op: u32, d: u32, s0: u32| 0xBE80_0000 | (d << 16) | (op << 8) | s0;
    let sop2 = |op: u32, d: u32, s0: u32, s1: u32| {
        0x8000_0000 | (op << 23) | (d << 16) | (s1 << 8) | s0
    };
    let vop1 = |op: u32, d: u32, s0: u32| 0x7E00_0000 | (d << 17) | (op << 9) | s0;
    let vopc = |op: u32, s0: u32, v1: u32| 0x7C00_0000 | (op << 17) | (v1 << 9) | s0;
    let sopp = |op: u32, imm: i16| 0xBF80_0000 | (op << 16) | u32::from(imm as u16);

    // 128-thread Wave64 mesh program shaped like `MS_VS_OctaSLODWind`: a lane-divergent top-level
    // `s_cbranch_execz` `If` whose arm holds a descriptor waterfall loop. The loop builds a 64-bit
    // address from the waterfall key and the high word reads the low word's carry through `src_scc`
    // (`s_add_u32 s13, 0, src_scc`) before an `s_load_dwordx4`. That carry depends only on the key,
    // so the arm is half-warp-local and the program must take `UniformW64Plan` (0 `OpSwitch`).
    let words: Vec<u32> = vec![
        sop1(0x04, 6, 126),          // 0: s_mov_b64 s[6:7], exec
        vop1(0x01, 1, 256),          // 1: v_mov_b32 v1, v0 (key = lid)
        vop1(0x01, 2, 128),          // 2: v_mov_b32 v2, 0
        vopc(0x91, 159, 0),          // 3: v_cmpx_lt_i32 exec, 31, v0 (lane-divergent)
        sopp(0x08, 12),              // 4: s_cbranch_execz +12 (-> word 17)
        sop1(0x04, 8, 126),          // 5: s_mov_b64 s[8:9], exec
        vop1(0x02, 10, 257),         // 6: v_readfirstlane_b32 s10, v1
        vopc(0xD2, 10, 1),           // 7: v_cmpx_eq_u32 exec, s10, v1
        sop2(0x00, 12, 0, 10),       // 8: s_add_u32 s12, s0, s10 (SCC = carry of the key)
        sop2(0x00, 13, 128, 253),    // 9: s_add_u32 s13, 0, src_scc
        0xF408_0706,                 // 10..11: s_load_dwordx4 s[28:31], s[12:13], 0
        0xFA00_0000,
        0xBF8C_C07F,                 // 12: s_waitcnt lgkmcnt(0)
        vop1(0x01, 2, 28),           // 13: v_mov_b32 v2, s28
        sop1(0x3A, 8, 8),            // 14: s_andn2_wrexec_b64 s[8:9], s[8:9]
        sopp(0x05, -10),             // 15: s_cbranch_scc1 -10 (-> word 6)
        sopp(0x00, 0),               // 16: s_nop 0
        sop1(0x04, 126, 6),          // 17: s_mov_b64 exec, s[6:7]
        sopp(0x0A, 0),               // 18: s_barrier
        vop1(0x01, 3, 2),            // 19: v_mov_b32 v3, v2
        S_ENDPGM,
    ];
    let opts = ShaderOptions {
        stage: ShaderStage::Mesh,
        target: paired_target(),
        wave64: true,
        vgprs: 8,
        user_sgpr_count: 4,
        workgroup_size: [128, 1, 1],
        mesh_max_vertices: 128,
        mesh_max_primitives: 128,
        ngg_es_verts: 128,
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&words_to_bytes(&words), &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let mut switches = 0usize;
    let mut barriers = 0usize;
    let mut wi = 5usize;
    while wi < compiled.words.len() {
        let wc = (compiled.words[wi] >> 16) as usize;
        let op = compiled.words[wi] & 0xFFFF;
        if op == OP_SWITCH {
            switches += 1;
        } else if op == OP_CONTROL_BARRIER {
            barriers += 1;
        }
        wi += wc.max(1);
    }
    assert_eq!(
        switches, 0,
        "waterfall address carry read through src_scc must keep UniformW64Plan (0 OpSwitch), got {switches}"
    );
    assert!(barriers >= 1, "expected the s_barrier as a workgroup barrier, got {barriers}");
}

pub(super) fn all_equal_diamond_mesh(shift: u32, out: u64) -> Vec<u8> {
    all_equal_diamond_mesh_with(shift, out, &[])
}

fn all_equal_diamond_mesh_with(shift: u32, out: u64, extra: &[u32]) -> Vec<u8> {
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let sopp = |op: u32, imm: i16| vec![0xBF80_0000 | (op << 16) | u32::from(imm as u16)];
    // `v_min_u32 v10, v10, v10` with a row DPP control and `fi:1`.
    let dpp_min = |ctrl: u32| {
        vec![
            0x2600_0000 | (10 << 17) | (10 << 9) | 0xFA,
            0xFF00_0000 | (1 << 18) | (ctrl << 8) | 10,
        ]
    };
    enum Item {
        I(Vec<u32>),
        Br(u32, &'static str),
        L(&'static str),
    }
    use Item::{Br, I, L};
    let items = vec![
        I(a("s_mov_b64", Some(Arg::S(6)), &[Arg::S(126)])),
        I(a(
            "v_lshrrev_b32",
            Some(Arg::V(1)),
            &[Arg::Lit(shift), Arg::V(0)],
        )),
        I(a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)])),
        I(a("v_cmpx_gt_u32", None, &[Arg::Lit(100), Arg::V(0)])),
        Br(0x08, "skip"), // s_cbranch_execz
        I(a("s_mov_b64", Some(Arg::S(12)), &[Arg::S(126)])),
        I(a("v_readfirstlane_b32", Some(Arg::S(19)), &[Arg::V(1)])),
        I(a("v_cmp_ne_u32", None, &[Arg::S(19), Arg::V(1)])),
        Br(0x07, "mixed"), // s_cbranch_vccnz
        I(extra.to_vec()),
        I(a("v_mov_b32", Some(Arg::V(3)), &[Arg::S(19)])),
        I(a("v_readfirstlane_b32", Some(Arg::S(20)), &[Arg::V(3)])),
        I(a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(20)])),
        I(a(
            "v_add_nc_u32",
            Some(Arg::V(2)),
            &[Arg::Code(135), Arg::V(2)],
        )),
        Br(0x02, "merge"), // s_branch
        L("mixed"),
        I(a("s_or_saveexec_b64", Some(Arg::S(50)), &[Arg::Code(193)])),
        I(a(
            "v_cndmask_b32",
            Some(Arg::V(10)),
            &[Arg::Code(193), Arg::V(1), Arg::S(50)],
        )),
        I(dpp_min(0xB1)),
        I(dpp_min(0x4E)),
        I(dpp_min(0x141)),
        I(dpp_min(0x140)),
        // v_permlanex16_b32 v11, v10, 0, 0
        I(vec![
            0xD778_0000 | 11,
            (0x80 << 18) | (0x80 << 9) | (256 + 10),
        ]),
        I(a("v_min_u32", Some(Arg::V(10)), &[Arg::V(11), Arg::V(10)])),
        I(a(
            "v_readlane_b32",
            Some(Arg::S(15)),
            &[Arg::V(10), Arg::Code(128)],
        )),
        I(a("v_min_u32", Some(Arg::V(10)), &[Arg::S(15), Arg::V(10)])),
        I(a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(50)])),
        I(a(
            "v_readlane_b32",
            Some(Arg::S(15)),
            &[Arg::V(10), Arg::Code(128 + 63)],
        )),
        I(a("s_cmp_eq_i32", None, &[Arg::S(15), Arg::Code(193)])),
        Br(0x05, "done"), // s_cbranch_scc1
        I(a("v_cmpx_eq_u32", None, &[Arg::S(15), Arg::V(1)])),
        I(a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(15)])),
        I(a(
            "v_add_nc_u32",
            Some(Arg::V(2)),
            &[Arg::Code(135), Arg::V(2)],
        )),
        I(a("s_andn2_wrexec_b64", Some(Arg::S(50)), &[Arg::S(50)])),
        Br(0x05, "mixed"), // s_cbranch_scc1
        L("done"),
        I(a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(12)])),
        L("merge"),
        I(sopp(0x00, 0)), // s_nop 0
        L("skip"),
        I(a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(6)])),
        I(sopp(0x0A, 0)), // s_barrier
        I(a(
            "v_lshlrev_b32",
            Some(Arg::V(4)),
            &[Arg::Code(130), Arg::V(0)],
        )),
        I(a(
            "v_add_nc_u32",
            Some(Arg::V(4)),
            &[Arg::Lit(out as u32), Arg::V(4)],
        )),
        I(a(
            "v_mov_b32",
            Some(Arg::V(5)),
            &[Arg::Lit((out >> 32) as u32)],
        )),
        I(vec![0xDC70_8000, 0x007D_0000 | (2 << 8) | 4]),
    ];
    let mut at = HashMap::new();
    let mut pc = 0usize;
    for item in &items {
        match item {
            I(w) => pc += w.len(),
            Br(..) => pc += 1,
            L(name) => {
                at.insert(*name, pc);
            }
        }
    }
    let mut words = Vec::new();
    for item in &items {
        match item {
            I(w) => words.extend_from_slice(w),
            Br(op, to) => {
                let rel = at[to] as i64 - (words.len() as i64 + 1);
                words.extend(sopp(*op, rel as i16));
            }
            L(_) => {}
        }
    }
    words.push(S_ENDPGM);
    words_to_bytes(&words)
}

pub(super) fn all_equal_diamond_opts() -> ShaderOptions {
    ShaderOptions {
        stage: ShaderStage::Mesh,
        target: paired_target(),
        wave64: true,
        vgprs: 16,
        user_sgpr_count: 4,
        workgroup_size: [128, 1, 1],
        mesh_max_vertices: 128,
        mesh_max_primitives: 128,
        ..ShaderOptions::default()
    }
}

fn count_switches_and_barriers(words: &[u32]) -> (usize, usize) {
    let (mut switches, mut barriers) = (0usize, 0usize);
    let mut wi = 5usize;
    while wi < words.len() {
        let wc = (words[wi] >> 16) as usize;
        let op = words[wi] & 0xFFFF;
        if op == OP_SWITCH {
            switches += 1;
        } else if op == OP_CONTROL_BARRIER {
            barriers += 1;
        }
        wi += wc.max(1);
    }
    (switches, barriers)
}

#[test]
fn paired_uniform_w64_plan_all_equal_diamond() {
    // The `AllEqual` diamond sits in the per-vertex arm with no barrier. Each half-warp can take
    // its own arm: both arms are read-only, use only half-local cross-lane work and restore EXEC
    // to the copy saved before the diamond, so the program must take `UniformW64Plan`
    // (0 `OpSwitch`) instead of the coop state machine. Shifts: 6 (every wave agrees), 5 (each
    // half agrees but the wave does not), 4 (no half agrees).
    for shift in [6, 5, 4] {
        let compiled = translate_gfx10_to_spirv(
            &all_equal_diamond_mesh(shift, 0x2000_0000),
            &all_equal_diamond_opts(),
        )
        .unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        let (switches, barriers) = count_switches_and_barriers(&compiled.words);
        assert_eq!(
            switches, 0,
            "an AllEqual diamond in the per-vertex arm must keep UniformW64Plan (0 OpSwitch), got {switches}"
        );
        assert!(
            barriers >= 1,
            "expected the s_barrier as a workgroup barrier, got {barriers}"
        );
    }
}

#[test]
fn paired_uniform_w64_plan_all_equal_diamond_matches_the_interpreter() {
    use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
    struct Zeros;
    impl Host for Zeros {
        fn read(&mut self, _: u64, out: &mut [u8]) -> bool {
            out.fill(0);
            true
        }
    }
    const OUT: u64 = 0x2000_0000;
    for shift in [6, 5, 4] {
        let code = all_equal_diamond_mesh(shift, OUT);
        let program = Program::new(&code, true).unwrap();
        let mut want = vec![0u32; 128];
        for wave in 0..2 {
            let mut start = Wave::new(0);
            start.s[usize::from(EXEC)] = u32::MAX;
            start.s[usize::from(EXEC) + 1] = u32::MAX;
            start.v[0] = std::array::from_fn(|lane| (wave * 64 + lane) as u32);
            let mut host = Zeros;
            let mut machine = Machine::new(&program, start, &mut host);
            machine.run().unwrap();
            want[wave * 64..wave * 64 + 64].copy_from_slice(&machine.wave.v[2]);
        }
        let expected: Vec<u32> = (0..128u32)
            .map(|lid| if lid < 100 { (lid >> shift) + 7 } else { 0 })
            .collect();
        assert_eq!(want, expected, "interpreter, shift {shift}");

        let compiled = translate_gfx10_to_spirv(&code, &all_equal_diamond_opts()).unwrap();
        assert_eq!(
            count_switches_and_barriers(&compiled.words).0,
            0,
            "planned, shift {shift}"
        );
        let mut mem = HashMap::new();
        simt::run_workgroup(&compiled.words, 128, &mut mem);
        let got: Vec<u32> = (0..128u64).map(|lid| mem[&(OUT + 4 * lid)]).collect();
        assert_eq!(
            got, want,
            "planned SPIR-V against the interpreter, shift {shift}"
        );
    }
}

#[test]
fn paired_w64_local_half_rejects_wave_any_and_unsafe_pair_break() {
    let sop1 = |op: u32, d: u32, s0: u32| 0xBE80_0000 | (d << 16) | (op << 8) | s0;
    let sop2 = |op: u32, d: u32, s0: u32, s1: u32| {
        0x8000_0000 | (op << 23) | (d << 16) | (s1 << 8) | s0
    };
    let vop1 = |op: u32, d: u32, s0: u32| 0x7E00_0000 | (d << 17) | (op << 9) | s0;
    let vopc = |op: u32, s0: u32, v1: u32| 0x7C00_0000 | (op << 17) | (v1 << 9) | s0;
    let sopp = |op: u32, imm: i16| 0xBF80_0000 | (op << 16) | u32::from(imm as u16);

    let opts = ShaderOptions {
        stage: ShaderStage::Mesh,
        wave64: true,
        workgroup_size: [128, 1, 1],
        user_sgpr_count: 4,
        mesh_max_vertices: 128,
        mesh_max_primitives: 128,
        target: paired_target(),
        ..ShaderOptions::default()
    };

    // Case 1: Genuine Wave64 `WaveActiveAnyTrue` (`v_cmp_lt_u32` + `s_and_b64 s[8:9], vcc, exec` +
    // `s_cbranch_scc0`) where both arms execute VALU under non-zero EXEC. Must NOT be localized into
    // `w64_local_half`: `UniformW64Plan` lowers it with 0 `OpSwitch` cases while still emitting
    // cross-half ballot exchange barriers (>= 2 `OpControlBarrier`s: ballot sync + `s_barrier`).
    let wave_any_words = vec![
        vopc(0xC1, 168, 0),    // 0: v_cmp_lt_u32 vcc, 40, v0 (lanes 41..63 -> Half 0 = 0, Half 1 != 0)
        sop2(0x0F, 8, 106, 126), // 1: s_and_b64 s[8:9], vcc, exec
        sopp(0x04, 1),         // 2: s_cbranch_scc0 +1 (-> word 4)
        vop1(0x01, 2, 129),    // 3: v_mov_b32 v2, 1 (runs under FULL EXEC when ANY lane matched!)
        sopp(0x0A, 0),         // 4: s_barrier
        S_ENDPGM,
    ];
    let c1 = translate_gfx10_to_spirv(&words_to_bytes(&wave_any_words), &opts).unwrap();
    assert_spirv_valid(&c1.as_bytes());
    let bars1 = count_op(&c1.words, ops::OP_CONTROL_BARRIER);
    assert!(
        bars1 >= 2,
        "WaveActiveAnyTrue branch must keep cross-half ballot sync (not localized), got only {bars1} OpControlBarrier(s)"
    );

    // Case 2: Unsound `MaskPairNz` loop break followed by VALU under stale non-zero EXEC before
    // restoring EXEC from `s[12:13]`. Must NOT be inlined!
    let unsafe_break_words = vec![
        sop1(0x04, 6, 126),     // 0: s_mov_b64 s[6:7], exec
        sop1(0x04, 12, 126),    // 1: s_mov_b64 s[12:13], exec
        sop1(0x04, 126, 12),
        vopc(0xC1, 168, 0),     // 3: v_cmp_lt_u32 vcc, 40, v0
        sop2(0x0F, 12, 12, 106),// 4: s_and_b64 s[12:13], s[12:13], vcc (MaskPairNz { reg: 12 })
        sopp(0x04, 2),          // 5: s_cbranch_scc0 +2 (-> word 8 exit)
        // 6: UNSAFE VALU on non-zero arm while EXEC is STILL non-zero on exiting half!
        vop1(0x01, 2, 129),
        sopp(0x02, -6),         // 7: s_branch -6 (-> word 2)
        sop1(0x04, 126, 6),     // 8: s_mov_b64 exec, s[6:7]
        sopp(0x0A, 0),          // 9: s_barrier
        S_ENDPGM,
    ];
    let c2 = translate_gfx10_to_spirv(&words_to_bytes(&unsafe_break_words), &opts).unwrap();
    assert_spirv_valid(&c2.as_bytes());
    let cases2 = count_cases(&c2.words);
    assert!(
        cases2 >= 5,
        "unsafe MaskPairNz break with stale EXEC VALU must NOT inline via w64_local_half, got {cases2} cases"
    );

    // Diverged `Break` inside a `(false, false)` `ExecZero` `If` inside a loop:
    // `if (s[12:13] == 0) { if (s14 == 0) break; }` leaves `(t_end, e_end) == (false, false)`.
    // If `z_depth[126]` is not collapsed on the surviving fallthrough, `126` falsely survives
    // `seed_zero_regs` even though Half 1 broke out on iter 0 with `EXEC == 0xFFFF_FFFF` while
    // Half 0 runs `v_add_nc_u32` on later iterations. Must NOT be inlined!
    let vop2 = |op: u32, d: u32, s0: u32, v1: u32| (op << 25) | (d << 17) | (v1 << 9) | s0;
    let sopc = |op: u32, s0: u32, s1: u32| 0xBF00_0000 | (op << 16) | (s1 << 8) | s0;
    let nested_false_false_break_words = vec![
        vop1(0x01, 2, 128),      // 0: v2 = 0
        sop1(0x03, 14, 128),     // 1: s14 = 0
        vopc(0xC1, 160, 0),      // 2: v_cmp_lt_u32 vcc, 32, v0 (Half 0 = 0, Half 1 = 0xFFFF_FFFF)
        sop1(0x04, 12, 106),     // 3: s_mov_b64 s[12:13], vcc
        // 4 (loop header): EXEC-dependent VALU must run on BOTH halves every iter!
        vop2(0x25, 2, 129, 2),   // 4: v_add_nc_u32 v2, 1, v2
        sop2(0x0F, 12, 12, 12),  // 5: s_and_b64 s[12:13], s[12:13], s[12:13] (MaskPairNz { reg: 12 })
        sopp(0x05, 2),           // 6: s_cbranch_scc1 +2 (-> word 9 skip_inner)
        sopc(0x06, 14, 128),     // 7: s_cmp_eq_u32 s14, 0
        sopp(0x05, 3),           // 8: s_cbranch_scc1 +3 (-> word 12 exit_loop!)
        sop2(0x00, 14, 14, 129), // 9: s_add_u32 s14, s14, 1
        sopc(0x0A, 14, 131),     // 10: s_cmp_lt_u32 s14, 3
        sopp(0x05, -8),          // 11: s_cbranch_scc1 -8 (-> word 4 loop header)
        sopp(0x0A, 0),           // 12: s_barrier
        S_ENDPGM,
    ];
    let c3 = translate_gfx10_to_spirv(&words_to_bytes(&nested_false_false_break_words), &opts).unwrap();
    assert_spirv_valid(&c3.as_bytes());
    let bars3 = count_op(&c3.words, ops::OP_CONTROL_BARRIER);
    // `UniformW64Plan` lowers the pre-loop `v_cmp_lt_u32` as a cross-half ballot sync (`TopBlock`),
    // the yield-free loop as `Plain` (full 64-bit `s[12:13]`), and `s_barrier` as `TopBlock`
    // (>= 2 `OpControlBarrier`s); buggy `w64_local_half` inlining would drop the ballot barrier to 1.
    assert!(
        bars3 >= 2,
        "diverged Break inside (false, false) ExecZero If must NOT inline via w64_local_half, got only {bars3} OpControlBarrier(s)"
    );

    // Guarded waterfall loop with `s_rem != EXEC` (`EXEC` narrowed after copying
    // `s_rem` so Half 0 has `EXEC == 0` while `s_rem != 0`). Wrapping in `if (my_word(EXEC) != 0)`
    // would skip all of Half 0's remaining lanes in `s_rem`! Must NOT be inlined!
    let unsafe_guarded_wf_words = vec![
        sop1(0x04, 6, 126),      // 0: s_mov_b64 s[6:7], exec
        sop1(0x04, 8, 126),      // 1: s_mov_b64 s[8:9], exec (s_rem = ALL!)
        vopc(0x91, 159, 0),      // 2: v_cmpx_lt_i32 exec, 31, v0 (Half 0 EXEC=0, Half 1 EXEC=ALL -> s_rem != EXEC!)
        vop1(0x02, 10, 256),     // 3 (wf header): v_readfirstlane_b32 s10, v0
        vopc(0xD2, 10, 0),       // 4: v_cmpx_eq_u32 exec, s10, v0
        vop1(0x01, 2, 10),       // 5: v_mov_b32 v2, s10
        sop1(0x3A, 8, 8),        // 6: s_andn2_wrexec_b64 s[8:9], s[8:9]
        sopp(0x05, -5),          // 7: s_cbranch_scc1 -5 (-> word 3)
        sop1(0x04, 126, 6),      // 8: s_mov_b64 exec, s[6:7]
        sopp(0x0A, 0),           // 9: s_barrier
        S_ENDPGM,
    ];
    let c4 = translate_gfx10_to_spirv(&words_to_bytes(&unsafe_guarded_wf_words), &opts).unwrap();
    assert_spirv_valid(&c4.as_bytes());
    let cases4 = count_cases(&c4.words);
    assert!(
        cases4 >= 4,
        "guarded waterfall loop with s_rem != EXEC must NOT inline via w64_local_half, got {cases4} cases"
    );

    // Waterfall loop with a loop-carried SGPR dependency (`s11` read before
    // `v_readfirstlane` and overwritten with `s10` after `v_readfirstlane`). Must NOT be inlined!
    let unsafe_carried_wf_words = vec![
        sop1(0x04, 6, 126),      // 0: s_mov_b64 s[6:7], exec
        sop1(0x03, 11, 128),     // 1: s_mov_b32 s11, 0 (Uniform at entry!)
        sop1(0x04, 8, 126),      // 2: s_mov_b64 s[8:9], exec
        vop2(0x25, 2, 11, 2),    // 3 (wf header): v_add_nc_u32 v2, s11, v2 (reads s11 BEFORE rfl!)
        vop1(0x02, 10, 256),     // 4: v_readfirstlane_b32 s10, v0
        vopc(0xD2, 10, 0),       // 5: v_cmpx_eq_u32 exec, s10, v0
        sop1(0x03, 11, 10),      // 6: s_mov_b32 s11, s10 (clobbers s11 with Waterfall for iter 2!)
        sop1(0x3A, 8, 8),        // 7: s_andn2_wrexec_b64 s[8:9], s[8:9]
        sopp(0x05, -6),          // 8: s_cbranch_scc1 -6 (-> word 3)
        sop1(0x04, 126, 6),      // 9: s_mov_b64 exec, s[6:7]
        sopp(0x0A, 0),           // 10: s_barrier
        S_ENDPGM,
    ];
    let c5 = translate_gfx10_to_spirv(&words_to_bytes(&unsafe_carried_wf_words), &opts).unwrap();
    assert_spirv_valid(&c5.as_bytes());
    let cases5 = count_cases(&c5.words);
    assert!(
        cases5 >= 4,
        "waterfall loop with loop-carried SGPR dependency must NOT inline via w64_local_half, got {cases5} cases"
    );

    // `v_fmac_f32 v1, 1.0, 2.0` reads per-lane `v1` as accumulator and MUST NOT
    // mark `v1` wave-uniform in `compute_uniform_readfirstlanes` (a subsequent `v_readfirstlane`
    // must still use cross-half sync rather than `w64_readfirstlane_uniform`).
    let fmac_rfl_words = vec![
        vop1(0x01, 1, 256),      // 0: v_mov_b32 v1, v0 (per-lane!)
        vop2(0x2B, 1, 0xF2, 0),  // 1: placeholder; test VOP3 v_fmac_f32 v1, 1.0, 2.0 below
        S_ENDPGM,
    ];
    let _ = fmac_rfl_words;
    // VOP3 `v_fmac_f32 v1, 1.0, 2.0`: op=0x12B, vdst=1, src0=0xF2 (1.0), src1=0xF4 (2.0)
    let vop3_fmac_rfl = vec![
        vop1(0x01, 1, 256),      // 0: v_mov_b32 v1, v0 (per-lane!)
        0xD52B_0001,             // 1..2: v_fmac_f32 v1, 1.0, 2.0 (VOP3: op=0x12B, vdst=1)
        (0xF4 << 9) | 0xF2,      // src0=1.0 (0xF2), src1=2.0 (0xF4) — NO vector src!
        vop1(0x02, 10, 257),     // 3: v_readfirstlane_b32 s10, v1 (MUST NOT be uniform!)
        sopp(0x0A, 0),           // 4: s_barrier
        S_ENDPGM,
    ];
    let c6 = translate_gfx10_to_spirv(&words_to_bytes(&vop3_fmac_rfl), &opts).unwrap();
    assert_spirv_valid(&c6.as_bytes());
    let bars6 = count_op(&c6.words, ops::OP_CONTROL_BARRIER);
    assert!(
        bars6 >= 2,
        "v_fmac_f32 reads per-lane dst and must NOT make v_readfirstlane_b32 uniform, got only {bars6} OpControlBarrier(s)"
    );

    // `s_and_b64 exec, exec, vccz` where `vcc` holds a per-lane ballot (`Mask`)
    // MUST NOT treat `vccz` (`Operand::Const(251)`) as `HalfTaint::Uniform` in `op64_taint`.
    let vccz_mask_exec_words = vec![
        vopc(0xC4, 0x84, 0),          // 0: v_cmp_gt_u32 vcc, 4, v0 (vcc = Mask)
        sop2(0x0F, 126, 126, 251),    // 1: s_and_b64 exec, exec, vccz (vccz is tainted!)
        sopp(0x0A, 0),                // 2: s_barrier
        S_ENDPGM,
    ];
    let c7 = translate_gfx10_to_spirv(&words_to_bytes(&vccz_mask_exec_words), &opts).unwrap();
    assert_spirv_valid(&c7.as_bytes());
    let bars7 = count_op(&c7.words, ops::OP_CONTROL_BARRIER);
    assert!(
        bars7 >= 2,
        "s_and_b64 exec, exec, vccz with masked vcc must NOT inline via w64_local_half, got only {bars7} OpControlBarrier(s)"
    );
}

/// - If A (`v0 < 40`: wave 0 lanes 0..39 across both halves, wave 1 none, so wave 1 skips it):
///   a 64-lane ballot read by `s_bcnt1_i32_b64` (s10 = 34), a `v_readfirstlane_b32` of
///   `v0 + 100` (s11 = 100) and `v5 = 1` on active lanes;
/// - If B (`v0 < 100`: wave 0 all 64 lanes, wave 1 lanes 0..35): a scalar loop of `2 + 2 * wave`
///   turns (wave 0: 2, wave 1: 4) whose every turn ballots `s12 < lane` and adds its
///   `s_bcnt1_i32_b64` to s14 (wave 0: 63 + 62 = 125; wave 1: 35 + 34 + 33 + 32 = 134).
///
/// Each invocation stores `(s10 << 24) | (s11 << 16) | (v5 << 15) | s14` at `s[0:1] + 4 * v0`.
fn s44b_hoisted_execz_mesh_words() -> Vec<u32> {
    s44b_hoisted_execz_mesh_words_with(false)
}

/// `nested`: If B's ballot loop runs inside a second, outer loop of two turns.
pub(super) fn s44b_hoisted_execz_mesh_words_with(nested: bool) -> Vec<u32> {
    enum It {
        I(Vec<u32>),
        B(u32, &'static str),
        L(&'static str),
    }
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        It::I(assemble(name, dst, src, Mods::default()).unwrap_or_else(|| panic!("assemble {name}")))
    };
    let (s, v, c) = (Arg::S, Arg::V, Arg::Code);
    let int = |n: u16| Arg::Code(128 + n);
    const EXECZ: u32 = 0x08;
    const SCC1: u32 = 0x05;
    let mut items = vec![
        a("s_mov_b32", Some(s(10)), &[int(7)]),
        a("s_mov_b32", Some(s(11)), &[int(9)]),
        a("v_mov_b32", Some(v(5)), &[int(0)]),
        a("v_add_nc_u32", Some(v(2)), &[Arg::Lit(100), v(0)]),
        a("v_cmpx_gt_u32", None, &[int(40), v(0)]),
        It::B(EXECZ, "end_a"),
        a("v_cmp_lt_u32", None, &[int(5), v(0)]),
        a("s_bcnt1_i32_b64", Some(s(10)), &[s(106)]),
        a("v_readfirstlane_b32", Some(s(11)), &[v(2)]),
        a("v_mov_b32", Some(v(5)), &[int(1)]),
        It::L("end_a"),
        a("s_mov_b64", Some(s(126)), &[c(0xC1)]),
        // Loop bound 2 + 2 * wave (wave from s3 bits 24+).
        a("v_and_b32", Some(v(3)), &[int(63), v(0)]),
        a("s_mov_b32", Some(s(14)), &[int(0)]),
        a("s_mov_b32", Some(s(12)), &[int(0)]),
        a("s_lshr_b32", Some(s(4)), &[s(3), int(24)]),
        a("s_lshl_b32", Some(s(15)), &[s(4), int(1)]),
        a("s_add_u32", Some(s(15)), &[s(15), int(2)]),
        a("v_cmpx_gt_u32", None, &[Arg::Lit(100), v(0)]),
        It::B(EXECZ, "end_b"),
        It::L("loop"),
        a("v_cmp_lt_u32", None, &[s(12), v(3)]),
        a("s_bcnt1_i32_b64", Some(s(13)), &[s(106)]),
        a("s_add_u32", Some(s(14)), &[s(14), s(13)]),
        a("s_add_u32", Some(s(12)), &[s(12), int(1)]),
        a("s_cmp_lt_u32", None, &[s(12), s(15)]),
        It::B(SCC1, "loop"),
        It::L("end_b"),
        a("s_mov_b64", Some(s(126)), &[c(0xC1)]),
        // v4 = (s10 << 24) | (s11 << 16) | (v5 << 15) | s14
        a("v_mov_b32", Some(v(6)), &[s(10)]),
        a("v_lshlrev_b32", Some(v(6)), &[int(24), v(6)]),
        a("v_mov_b32", Some(v(7)), &[s(11)]),
        a("v_lshlrev_b32", Some(v(7)), &[int(16), v(7)]),
        a("v_or_b32", Some(v(6)), &[v(7), v(6)]),
        a("v_lshlrev_b32", Some(v(8)), &[int(15), v(5)]),
        a("v_or_b32", Some(v(6)), &[v(8), v(6)]),
        a("v_or_b32", Some(v(4)), &[s(14), v(6)]),
        // global_store_dword v[10:11], v4, off with v[10:11] = s[0:1] + 4 * v0
        a("v_lshlrev_b32", Some(v(9)), &[int(2), v(0)]),
        a("v_add_nc_u32", Some(v(10)), &[s(0), v(9)]),
        a("v_mov_b32", Some(v(11)), &[s(1)]),
        It::I(vec![0xDC70_8000, 0x007D_040A]),
    ];
    if nested {
        let at_loop = items.iter().position(|it| matches!(it, It::L("loop"))).unwrap();
        let outer = vec![
            a("s_mov_b32", Some(s(16)), &[int(0)]),
            It::L("outer"),
            a("s_mov_b32", Some(s(12)), &[int(0)]),
        ];
        items.splice(at_loop..at_loop, outer);
        let at_end = items.iter().position(|it| matches!(it, It::L("end_b"))).unwrap();
        let close = vec![
            a("s_add_u32", Some(s(16)), &[s(16), int(1)]),
            a("s_cmp_lt_u32", None, &[s(16), int(2)]),
            It::B(SCC1, "outer"),
        ];
        items.splice(at_end..at_end, close);
    }
    let mut at = HashMap::new();
    let mut pos = 0usize;
    for it in &items {
        match it {
            It::I(w) => pos += w.len(),
            It::B(..) => pos += 1,
            It::L(name) => {
                at.insert(*name, pos);
            }
        }
    }
    let mut words = Vec::new();
    for it in &items {
        match it {
            It::I(w) => words.extend_from_slice(w),
            It::B(op, target) => {
                let rel = at[target] as i64 - (words.len() as i64 + 1);
                words.push(0xBF80_0000 | (op << 16) | u32::from(rel as i16 as u16));
            }
            It::L(_) => {}
        }
    }
    words.push(S_ENDPGM);
    words
}

fn s44b_hoisted_execz_mesh_expected(lid: u32) -> u32 {
    if lid < 64 {
        (34 << 24) | (100 << 16) | (u32::from(lid < 40) << 15) | 125
    } else {
        (7 << 24) | (9 << 16) | 134
    }
}

#[test]
fn paired_uniform_w64_mesh_hoists_yields_out_of_execz_if_arms() {
    let words = s44b_hoisted_execz_mesh_words();
    let code = words_to_bytes(&words);
    let opts = ShaderOptions {
        stage: ShaderStage::Mesh,
        target: paired_target(),
        wave64: true,
        vgprs: 16,
        user_sgpr_count: 2,
        workgroup_size: [128, 1, 1],
        mesh_max_vertices: 128,
        mesh_max_primitives: 128,
        ..ShaderOptions::default()
    };
    assert_eq!(s44b_hoisted_execz_mesh_expected(0), 0x2264_807D);
    assert_eq!(s44b_hoisted_execz_mesh_expected(64), 0x0709_0086);

    let (compiled, census) = uniform_w64_census(&code, &opts);
    let compiled = compiled.unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    assert_eq!(census.path, "uniform_w64", "refused: {}", census.refused);
    assert_eq!(census.hoisted_ifs, 2);
    assert_eq!(census.hoisted_yields, 3);
    let count = |op| count_op(&compiled.words, op);
    assert_eq!(count(OP_SWITCH), 0, "expected no cooperative state machine");
    // The 2 top-level `v_cmpx` ballots + 3 hoisted yields + 1 loop exit test
    // + 1 entry barrier from `init_mesh_outputs_uniform`.
    assert_eq!(count(OP_CONTROL_BARRIER), 7);
    // The workgroup-uniform loop of If B + 1 primitive default-cull loop from `init_mesh_outputs_uniform`.
    assert_eq!(count(OP_LOOP_MERGE), 2);

    // An `s_barrier` inside the execz arm cannot be hoisted: the state machine stays.
    let sopp_barrier = 0xBF8A_0000u32;
    let at_mov = words
        .iter()
        .position(|&w| w == assemble("v_mov_b32", Some(Arg::V(5)), &[Arg::Code(129)], Mods::default()).unwrap()[0])
        .unwrap();
    let mut with_barrier = words.clone();
    with_barrier.insert(at_mov, sopp_barrier);
    let at_execz = with_barrier.iter().position(|&w| w >> 16 == 0xBF88).unwrap();
    with_barrier[at_execz] += 1;
    let (compiled, census) = uniform_w64_census(&words_to_bytes(&with_barrier), &opts);
    assert_spirv_valid(&compiled.unwrap().as_bytes());
    assert_eq!(census.path, "coop_state_machine");
    assert_eq!(census.hoisted_ifs, 0);
}

#[test]
fn writes_any_memory_goes_by_encoding_not_by_name_infix() {
    // The read-only check of `AllEqual` arms went by `name.contains("_store_")` /
    // `"_atomic_"`, which a plain `image_store` and LDS atomics such as `ds_add_u32` passed.
    let cases: &[(&[u32], &str, bool)] = &[
        (&[0xF020_0F08, 0x0002_0004], "image_store", true),
        (&[0xF000_0F08, 0x0002_0004], "image_load", false),
        (&[0xD800_0000, 2 | (3 << 8)], "ds_add_u32", true),
        (&[0xD800_0000 | (0x0D << 18), 2 | (3 << 8)], "ds_write_b32", true),
        (&[0xD800_0000 | (0x36 << 18), 2 | (3 << 24)], "ds_read_b32", false),
        (&[0xDC70_8000, 0x007D_0204], "global_store_dword", true),
        (&[0xDC30_8000, 0x037D_0004], "global_load_dword", false),
        (&[0xF440_0000, 0xFA00_0000], "s_store_dword", true),
        (&[0xF400_0000, 0xFA00_0000], "s_load_dword", false),
    ];
    for &(words, want_name, want) in cases {
        let mut w = words.to_vec();
        w.push(S_ENDPGM);
        let program = crate::gfx10::exec::Program::new(&words_to_bytes(&w), true).unwrap();
        let inst = &program.insts[0];
        let name = inst.name().unwrap();
        assert_eq!(name, want_name, "fixture decodes as {name}");
        assert_eq!(super::super::wave64::writes_any_memory(inst, name), want, "{name}");
    }
    for extra in [&[0xF020_0F08u32, 0x0002_0004][..], &[0xD800_0000u32, 2 | (3 << 8)][..]] {
        let code = all_equal_diamond_mesh_with(5, 0x2000_0000, extra);
        let opts = ShaderOptions {
            strip_custom_ext_for_validation: true,
            ..all_equal_diamond_opts()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
    }
}

#[test]
fn paired_uniform_w64_mesh_nested_hoisted_loops_get_their_own_exit_slots() {
    // Each hoisted loop ends with "write my wave's active flag, barrier, read every wave's
    // flag". After an inner loop's last read there is no barrier before the outer loop writes its
    // flag (the outer body already yielded), so a fast wave could overwrite a slot a slow wave
    // has not read yet. Each nesting depth gets its own slot array instead.
    let opts = ShaderOptions {
        stage: ShaderStage::Mesh,
        target: paired_target(),
        wave64: true,
        vgprs: 16,
        user_sgpr_count: 2,
        workgroup_size: [128, 1, 1],
        mesh_max_vertices: 128,
        mesh_max_primitives: 128,
        ..ShaderOptions::default()
    };
    let workgroup_vars = |words: &[u32]| {
        spirv_ops(words).filter(|(op, a)| *op == OP_VARIABLE && a.get(2) == Some(&SC_WORKGROUP)).count()
    };
    let mut vars = Vec::new();
    for nested in [false, true] {
        let code = words_to_bytes(&s44b_hoisted_execz_mesh_words_with(nested));
        let (compiled, census) = uniform_w64_census(&code, &opts);
        let compiled = compiled.unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        assert_eq!(census.path, "uniform_w64", "nested={nested} refused: {}", census.refused);
        // One (or two nested) workgroup-uniform loops + 1 primitive default-cull loop from `init_mesh_outputs_uniform`.
        assert_eq!(count_op(&compiled.words, OP_LOOP_MERGE), if nested { 3 } else { 2 });
        vars.push(workgroup_vars(&compiled.words));
    }
    assert_eq!(vars[1], vars[0] + 1, "the inner loop must get its own exit-slot array: {vars:?}");
}

fn count_named_fn_calls(words: &[u32], name: &str) -> usize {
    let Some(id) = named_id(words, OP_NAME, name) else { return 0 };
    spirv_ops(words).filter(|(op, a)| *op == OP_FUNCTION_CALL && a.get(2) == Some(&id)).count()
}

#[test]
fn paired_masked_w64_compute_exits_coop_and_validates() {
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let sopp = |op: u32, imm: i16| vec![0xBF80_0000 | (op << 16) | u32::from(imm as u16)];
    let mut words = Vec::new();
    words.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(48), Arg::V(0)]));
    let br_early = words.len();
    words.extend(sopp(0x08, 0)); // s_cbranch_execz -> exit
    words.extend(a("s_mov_b64", Some(Arg::S(6)), &[Arg::S(126)]));
    words.extend(a("v_cmpx_lt_u32", None, &[Arg::V(0), Arg::Lit(24)]));
    let br_inner = words.len();
    words.extend(sopp(0x08, 0)); // s_cbranch_execz -> skip_inner
    words.extend(a("v_add_nc_u32", Some(Arg::V(1)), &[Arg::V(0), Arg::Code(129)]));
    let skip_inner = words.len();
    words[br_inner] = sopp(0x08, (skip_inner as i64 - br_inner as i64 - 1) as i16)[0];
    words.extend(a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(6)]));
    words.extend(a("v_readfirstlane_b32", Some(Arg::S(8)), &[Arg::V(1)]));
    words.extend(sopp(0x0A, 0)); // s_barrier
    words.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(32), Arg::V(0)]));
    let br_post = words.len();
    words.extend(sopp(0x08, 0)); // s_cbranch_execz -> exit
    words.extend(a("v_add_nc_u32", Some(Arg::V(2)), &[Arg::S(8), Arg::V(0)]));
    let exit_pc = words.len();
    words[br_early] = sopp(0x08, (exit_pc as i64 - br_early as i64 - 1) as i16)[0];
    words[br_post] = sopp(0x08, (exit_pc as i64 - br_post as i64 - 1) as i16)[0];
    words.push(S_ENDPGM);
    let code = words_to_bytes(&words);

    for wg_x in [64u32, 128, 1024] {
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [wg_x, 1, 1],
            target: paired_target(),
            ..ShaderOptions::default()
        };
        let (compiled, census) = uniform_w64_census(&code, &opts);
        let compiled = compiled.unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        assert_eq!(
            census.path, "masked_w64_compute",
            "wg=[{wg_x},1,1] should graduate out of coop_state_machine"
        );
        let (switches, barriers) = count_switches_and_barriers(&compiled.words);
        assert_eq!(switches, 0, "wg=[{wg_x},1,1] must not emit cooperative OpSwitch");
        assert!(barriers >= 1, "wg=[{wg_x},1,1] must keep workgroup barrier");
        if wg_x == 64 {
            assert_eq!(
                count_op(&compiled.words, ops::OP_ATOMIC_I_ADD),
                0,
                "single-wave [64,1,1] masked compute needs no w64_pair_sync spin-loop"
            );
        } else {
            assert!(
                count_named_fn_calls(&compiled.words, "w64_pair_sync") >= 1,
                "multi-wave [{wg_x},1,1] cross-half v_readfirstlane should use w64_pair_sync"
            );
        }
    }
}

#[test]
fn paired_masked_w64_compute_all_equal_diamond_and_p94k_write_guard() {
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let sopp = |op: u32, imm: i16| vec![0xBF80_0000 | (op << 16) | u32::from(imm as u16)];
    let dpp_min = |ctrl: u32| {
        vec![
            0x2600_0000 | (10 << 17) | (10 << 9) | 0xFA,
            0xFF00_0000 | (1 << 18) | (ctrl << 8) | 10,
        ]
    };
    let build_compute_diamond = |extra: &[u32]| -> Vec<u8> {
        enum Item {
            I(Vec<u32>),
            Br(u32, &'static str),
            L(&'static str),
        }
        use Item::{Br, I, L};
        let items = vec![
            I(a("v_cmpx_gt_u32", None, &[Arg::Lit(96), Arg::V(0)])),
            Br(0x08, "exit"), // s_cbranch_execz -> exit
            I(a("s_mov_b64", Some(Arg::S(6)), &[Arg::S(126)])),
            I(a("v_lshrrev_b32", Some(Arg::V(1)), &[Arg::Lit(5), Arg::V(0)])),
            I(a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)])),
            I(a("v_cmpx_gt_u32", None, &[Arg::Lit(80), Arg::V(0)])),
            Br(0x08, "skip"), // s_cbranch_execz
            I(a("s_mov_b64", Some(Arg::S(12)), &[Arg::S(126)])),
            I(a("v_readfirstlane_b32", Some(Arg::S(19)), &[Arg::V(1)])),
            I(a("v_cmp_ne_u32", None, &[Arg::S(19), Arg::V(1)])),
            Br(0x07, "mixed"), // s_cbranch_vccnz
            I(extra.to_vec()),
            I(a("v_mov_b32", Some(Arg::V(3)), &[Arg::S(19)])),
            I(a("v_readfirstlane_b32", Some(Arg::S(20)), &[Arg::V(3)])),
            I(a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(20)])),
            I(a("v_add_nc_u32", Some(Arg::V(2)), &[Arg::Code(135), Arg::V(2)])),
            Br(0x02, "merge"), // s_branch
            L("mixed"),
            I(a("s_or_saveexec_b64", Some(Arg::S(50)), &[Arg::Code(193)])),
            I(a("v_cndmask_b32", Some(Arg::V(10)), &[Arg::Code(193), Arg::V(1), Arg::S(50)])),
            I(dpp_min(0xB1)),
            I(dpp_min(0x4E)),
            I(dpp_min(0x141)),
            I(dpp_min(0x140)),
            I(vec![0xD778_0000 | 11, (0x80 << 18) | (0x80 << 9) | (256 + 10)]),
            I(a("v_min_u32", Some(Arg::V(10)), &[Arg::V(11), Arg::V(10)])),
            I(a("v_readlane_b32", Some(Arg::S(15)), &[Arg::V(10), Arg::Code(128)])),
            I(a("v_min_u32", Some(Arg::V(10)), &[Arg::S(15), Arg::V(10)])),
            I(a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(50)])),
            I(a("v_readlane_b32", Some(Arg::S(15)), &[Arg::V(10), Arg::Code(128 + 63)])),
            I(a("s_cmp_eq_i32", None, &[Arg::S(15), Arg::Code(193)])),
            Br(0x05, "done"), // s_cbranch_scc1
            I(a("v_cmpx_eq_u32", None, &[Arg::S(15), Arg::V(1)])),
            I(a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(15)])),
            I(a("v_add_nc_u32", Some(Arg::V(2)), &[Arg::Code(135), Arg::V(2)])),
            I(a("s_andn2_wrexec_b64", Some(Arg::S(50)), &[Arg::S(50)])),
            Br(0x05, "mixed"), // s_cbranch_scc1
            L("done"),
            I(a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(12)])),
            L("merge"),
            I(sopp(0x00, 0)),
            L("skip"),
            I(a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(6)])),
            I(sopp(0x0A, 0)), // s_barrier
            L("exit"),
        ];
        let mut at = HashMap::new();
        let mut pc = 0usize;
        for item in &items {
            match item {
                I(w) => pc += w.len(),
                Br(..) => pc += 1,
                L(name) => {
                    at.insert(*name, pc);
                }
            }
        }
        let mut words = Vec::new();
        for item in &items {
            match item {
                I(w) => words.extend_from_slice(w),
                Br(op, to) => {
                    let rel = at[to] as i64 - (words.len() as i64 + 1);
                    words.extend(sopp(*op, rel as i16));
                }
                L(_) => {}
            }
        }
        words.push(S_ENDPGM);
        words_to_bytes(&words)
    };

    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        vgprs: 16,
        user_sgpr_count: 4,
        workgroup_size: [128, 1, 1],
        target: paired_target(),
        ..ShaderOptions::default()
    };

    // Read-only AllEqual arm: the diamond runs in w64_local_half (only the top-level early-exit
    // v_cmpx outside the diamond calls w64_pair_sync).
    let (clean_res, clean_census) = uniform_w64_census(&build_compute_diamond(&[]), &opts);
    let clean = clean_res.unwrap();
    assert_spirv_valid(&clean.as_bytes());
    assert_eq!(clean_census.path, "masked_w64_compute");
    let clean_syncs = count_named_fn_calls(&clean.words, "w64_pair_sync");
    assert_eq!(
        clean_syncs, 1,
        "only the top-level early-exit v_cmpx should call w64_pair_sync; AllEqual diamond must stay half-local"
    );

    // Placing `image_store` or LDS atomic `ds_add_u32` inside the AllEqual scalar arm
    // must be refused by `writes_any_memory`, forcing the diamond out of `w64_local_half` onto
    // full cross-half Wave64 (`w64_pair_sync` calls strictly greater than clean).
    for (label, extra) in [
        ("image_store", &[0xF020_0F08u32, 0x0002_0004][..]),
        ("ds_add_u32", &[0xD800_0000u32, 2 | (3 << 8)][..]),
    ] {
        let val_opts = ShaderOptions {
            strip_custom_ext_for_validation: true,
            ..opts.clone()
        };
        let (res, census) = uniform_w64_census(&build_compute_diamond(extra), &val_opts);
        let compiled = res.unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        assert_eq!(census.path, "masked_w64_compute");
        let syncs = count_named_fn_calls(&compiled.words, "w64_pair_sync");
        assert!(
            syncs > clean_syncs,
            "{label} inside AllEqual arm must be rejected by w64_local_half ({syncs} <= {clean_syncs})"
        );
    }
}

#[test]
fn paired_masked_w64_compute_refuses_unsafe_barriers_and_guards() {
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let sopp = |op: u32, imm: i16| vec![0xBF80_0000 | (op << 16) | u32::from(imm as u16)];
    let base_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        workgroup_size: [128, 1, 1],
        target: paired_target(),
        ..ShaderOptions::default()
    };

    // 1. Divergent `If` containing an `s_barrier` before a top-level `s_barrier` must stay on
    //    `coop_state_machine`.
    let mut pre_nested = Vec::new();
    pre_nested.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(48), Arg::V(0)]));
    let br = pre_nested.len();
    pre_nested.extend(sopp(0x08, 0));
    pre_nested.extend(sopp(0x0A, 0)); // divergent s_barrier inside If arm
    let after = pre_nested.len();
    pre_nested[br] = sopp(0x08, (after as i64 - br as i64 - 1) as i16)[0];
    pre_nested.extend(sopp(0x0A, 0)); // top-level s_barrier
    pre_nested.push(S_ENDPGM);
    let (res, census) = uniform_w64_census(&words_to_bytes(&pre_nested), &base_opts);
    assert_spirv_valid(&res.unwrap().as_bytes());
    assert_eq!(census.path, "coop_state_machine");

    // 2. Top-level `s_barrier` followed by a nested `If` containing an `s_barrier` in `post_tail`
    //    (e.g. loop/branch barriers after an earlier top-level barrier) MUST be refused so no
    //    non-uniform barrier can ever leak into `post_tail` after `if (exited) return;`.
    let mut post_nested = Vec::new();
    post_nested.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(96), Arg::V(0)]));
    let br_e = post_nested.len();
    post_nested.extend(sopp(0x08, 0)); // early exit -> exit
    post_nested.extend(sopp(0x0A, 0)); // top-level s_barrier
    post_nested.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(32), Arg::V(0)]));
    let br_d = post_nested.len();
    post_nested.extend(sopp(0x08, 0)); // divergent skip over post_tail barrier
    post_nested.extend(sopp(0x0A, 0)); // nested s_barrier in post_tail!
    let join = post_nested.len();
    post_nested[br_d] = sopp(0x08, (join as i64 - br_d as i64 - 1) as i16)[0];
    post_nested.extend(a("v_mov_b32", Some(Arg::V(1)), &[Arg::Code(129)]));
    let exit_pc = post_nested.len();
    post_nested[br_e] = sopp(0x08, (exit_pc as i64 - br_e as i64 - 1) as i16)[0];
    post_nested.push(S_ENDPGM);
    let (res, census) = uniform_w64_census(&words_to_bytes(&post_nested), &base_opts);
    assert_spirv_valid(&res.unwrap().as_bytes());
    assert_eq!(
        census.path, "coop_state_machine",
        "nested s_barrier inside post_tail must never graduate to masked_w64_compute"
    );

    let simple_early_exit = words_to_bytes(&[
        0x7DA8_0088, // v_cmpx_gt_u32 exec, 8, v0
        0xBF88_0001, // s_cbranch_execz +1 -> skip s_barrier
        0xBF8A_0000, // s_barrier
        S_ENDPGM,
    ]);
    let (res, census) = uniform_w64_census(
        &simple_early_exit,
        &ShaderOptions {
            dispatch_threads: true,
            ..base_opts.clone()
        },
    );
    assert_spirv_valid(&res.unwrap().as_bytes());
    assert_eq!(census.path, "coop_state_machine");

    let (res, census) = uniform_w64_census(
        &simple_early_exit,
        &ShaderOptions {
            lds_bytes: 32 * 1024,
            ..base_opts.clone()
        },
    );
    assert_spirv_valid(&res.unwrap().as_bytes());
    assert_eq!(census.path, "coop_state_machine");

    // 4. Non-pure cross-half `v_readlane_b32` inside a masked wave64 compute shader must run
    //    through cross-half `w64_pair_sync` (not half-local) and validate.
    let readlane_words = [
        (0xD5u32 << 24) | (0x361u32 << 16) | 5, // v_writelane_b32 v5, s0, 0
        128u32 << 9,
        0x7E0A_0281, // v_mov_b32 v5, 1 (non-pure)
        (0xD5u32 << 24) | (0x360u32 << 16) | 4, // v_readlane_b32 s4, v5, 0
        261 | (128u32 << 9),
        0x7DA8_0088, // v_cmpx_gt_u32 exec, 8, v0
        0xBF88_0001, // s_cbranch_execz +1 -> skip s_barrier
        0xBF8A_0000, // s_barrier
        S_ENDPGM,
    ];
    let (res, census) = uniform_w64_census(&words_to_bytes(&readlane_words), &base_opts);
    let compiled = res.unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    assert_eq!(census.path, "masked_w64_compute");
    assert!(
        count_named_fn_calls(&compiled.words, "w64_pair_sync") >= 2,
        "non-pure v_readlane_b32 and v_cmpx must use cross-half w64_pair_sync"
    );
}

fn find_opcode_words(words: &[u32], opcode: u32) -> Vec<&[u32]> {
    instructions(words).filter(|w| w[0] & 0xffff == opcode).collect()
}

#[test]
fn cfg_split_paired_w64_blocks_splits_around_barriers_and_keeps_left_out() {
    let words = [
        0xBE80_0380, // s_mov_b32 s0, 0
        0xBF8A_0000, // s_barrier (offset 4)
        0xBE81_0381, // s_mov_b32 s1, 1
        0xBF8A_0000, // s_barrier (offset 12, left out)
        0xBF81_0000, // s_endpgm
    ];
    let bytes = words_to_bytes(&words);
    let mut cfg = Cfg::build(&bytes, true, 1).expect("valid cfg");
    assert_eq!(cfg.blocks.len(), 1);

    let mut left_out = std::collections::HashSet::new();
    left_out.insert(12usize);
    cfg.split_paired_w64_blocks(&left_out);

    assert!(cfg.blocks.len() >= 3);
    assert_eq!(cfg.blocks[1].insts.len(), 1);
    assert_eq!(cfg.blocks[1].insts[0].name(), Some("s_barrier"));
    assert_eq!(cfg.blocks[1].insts[0].offset, 4);
    assert!(cfg.blocks[2].insts.iter().any(|i| i.offset == 12));
}

#[test]
fn cfg_sgpr_liveness_tracks_sgpr_and_scc_across_blocks() {
    let mut code = Vec::new();
    code.extend(op("s_mov_b32", Some(Arg::S(0)), &[Arg::Code(129)]));
    code.extend(op("s_cmp_eq_u32", None, &[Arg::S(0), Arg::Code(129)]));
    code.push(0xBF84_0001); // s_cbranch_scc0 +1
    code.extend(op("s_add_u32", Some(Arg::S(1)), &[Arg::S(0), Arg::Code(130)]));
    code.extend(op("v_add_f32", Some(Arg::V(0)), &[Arg::V(0), Arg::V(1)]));
    code.push(S_ENDPGM);

    let bytes = words_to_bytes(&code);
    let cfg = Cfg::build(&bytes, true, 2).expect("valid cfg");
    let (live_in, _live_out, _scc_in, _scc_out) = cfg.compute_sgpr_liveness(true, |_, _, _| {});

    assert!(live_in.len() == cfg.blocks.len());
    assert!(live_in[1][0]);
    let last = cfg.blocks.len() - 1;
    assert!(live_in[last][126]);
    assert!(live_in[last][127]);

    let cmp_inst = &cfg.blocks[0].insts[1];
    let cmp_fields = cmp_inst.fields(true);
    assert!(inst_writes_scc(cmp_inst.name().unwrap()));
    assert!(!inst_reads_scc(&cmp_fields, cmp_inst.name().unwrap()));

    let mut r = [false; 128];
    let mut w = [false; 128];
    let (sr, sw) = collect_liveness_rw(
        cmp_inst,
        &cmp_fields,
        cmp_inst.name().unwrap(),
        true,
        &mut r,
        &mut w,
    );
    assert!(!sr && sw);
    assert!(r[0]);

    let mut csel_code = op("s_cselect_b32", Some(Arg::S(2)), &[Arg::S(0), Arg::S(1)]);
    csel_code.push(S_ENDPGM);
    let csel_bytes = words_to_bytes(&csel_code);
    let csel_cfg = Cfg::build(&csel_bytes, true, 1).expect("valid cfg");
    let csel_inst = &csel_cfg.blocks[0].insts[0];
    assert!(inst_reads_scc(&csel_inst.fields(true), "s_cselect_b32"));
    assert!(!inst_writes_scc("s_cselect_b32"));
}

#[test]
fn wave64_native_invariance_and_paired_support() {
    let native_target = Target::default();
    assert_eq!(native_target.wave64, Wave64::Native);
    assert_eq!(native_target.unported(), None);

    let paired = paired_target();
    assert_eq!(paired.wave64, Wave64::Paired);
    assert_eq!(paired.unported(), None);

    let mut vars = Wave64Vars::default();
    assert!(!vars.active());
    vars.plan = Wave64Plan {
        active: true,
        ..Wave64Plan::default()
    };
    assert!(vars.active());

    let mut code = Vec::new();
    code.extend(op("s_and_saveexec_b64", Some(Arg::S(4)), &[Arg::S(2)]));
    code.push(0xBF88_0001); // s_cbranch_execz +1
    code.extend(op("v_add_f32", Some(Arg::V(0)), &[Arg::V(0), Arg::V(1)]));
    code.push(S_ENDPGM);
    let bytes = words_to_bytes(&code);

    let native_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        workgroup_size: [64, 1, 1],
        vgprs: 2,
        target: native_target,
        ..ShaderOptions::default()
    };
    let paired_opts = ShaderOptions {
        target: paired,
        ..native_opts.clone()
    };

    let native_compiled = translate_gfx10_to_spirv(&bytes, &native_opts).expect("native wave64 compiles");
    assert_spirv_valid(&native_compiled.as_bytes());
    let mm = find_opcode_words(&native_compiled.words, OP_MEMORY_MODEL);
    assert_eq!(mm.len(), 1);
    assert_eq!(mm[0][2], MEM_MODEL_GLSL450);

    let paired_compiled = translate_gfx10_to_spirv(&bytes, &paired_opts).expect("paired wave64 compiles");
    assert_spirv_valid(&paired_compiled.as_bytes());

    let hash_once = |o: &ShaderOptions| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        o.hash(&mut h);
        h.finish()
    };
    assert_eq!(hash_once(&native_opts), hash_once(&native_opts));
    assert_ne!(hash_once(&native_opts), hash_once(&paired_opts));
}

fn fma_before_ballot(stage: ShaderStage) -> (Vec<u8>, ShaderOptions) {
    use Arg::{Code, S, V};
    // Full-EXEC arm so v_fma_f32 joins fused_group and v_cmp_lt_u32 (which does not read v3)
    // reaches coop_yield / w64_hoist_yield with the group still open.
    let mut arm = op("v_fma_f32", Some(V(3)), &[V(0), V(1), V(2)]);
    arm.extend(op("v_cmp_lt_u32", None, &[Code(128 + 5), V(0)]));
    arm.extend(op("s_bcnt1_i32_b64", Some(S(10)), &[S(106)]));
    let mut words = op("s_cmp_eq_u32", None, &[S(0), Code(129)]);
    words.push(0xBF85_0000 | arm.len() as u32); // s_cbranch_scc1
    words.extend(arm);
    if stage == ShaderStage::Compute {
        // Divergent s_barrier after the arm forces cooperative dispatch while keeping EXEC full above.
        words.extend(op("v_cmpx_gt_u32", None, &[Code(128 + 40), V(0)]));
        words.push(0xBF88_0001); // s_cbranch_execz +1
        words.push(0xBF8A_0000); // s_barrier
        words.extend(op("s_mov_b64", Some(S(126)), &[Code(0xC1)]));
    }
    words.extend(op("v_add_f32", Some(V(0)), &[S(10), V(3)]));
    words.push(S_ENDPGM);
    let opts = ShaderOptions {
        stage,
        wave64: true,
        workgroup_size: [128, 1, 1],
        target: Target {
            wave64: Wave64::Paired,
            ..super::denormals::nvidia()
        },
        ..ShaderOptions::default()
    };
    (words_to_bytes(&words), opts)
}

#[test]
fn grouped_fma_before_cooperative_ballot_validates() {
    let (code, opts) = fma_before_ballot(ShaderStage::Compute);
    let (compiled, census) = uniform_w64_census(&code, &opts);
    assert_eq!(census.path, "coop_state_machine");
    assert_spirv_valid(&compiled.unwrap().as_bytes());
}

#[test]
fn grouped_fma_before_hoisted_ballot_validates() {
    let (code, opts) = fma_before_ballot(ShaderStage::Mesh);
    let (compiled, census) = uniform_w64_census(&code, &opts);
    assert_eq!(census.hoisted_yields, 1);
        // CullPrimitiveEXT is an OpTypeArray of bool (VUID-...-07036 allows it); spirv-val
    // before SPIRV-Tools #6155 wrongly asks for a scalar bool: known false positive.
    assert_spirv_valid_except(&compiled.unwrap().as_bytes(), &["VUID-CullPrimitiveEXT-CullPrimitiveEXT-07036"]);
}

#[test]
fn a_deferred_v_readfirstlane_into_scalar_code_134_leaves_s6() {
    use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
    struct Zeros;
    impl Host for Zeros {
        fn read(&mut self, _: u64, out: &mut [u8]) -> bool {
            out.fill(0);
            true
        }
    }
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| assemble(name, dst, src, Mods::default()).unwrap();
    let sopp = |op: u32, imm: i16| 0xBF80_0000 | (op << 16) | u32::from(imm as u16);
    // v_readfirstlane_b32 into scalar code 134 after the barrier of one arm, which a uniform-if
    // plan defers to the merge; masked to 7 bits it would land on s6, the EXEC saved before the if.
    let rfl_134 = 0x7E00_0000u32 | 134 << 17 | 0x02 << 9 | 256;
    let mut then_arm = Vec::new();
    then_arm.extend(a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(129)]));
    then_arm.push(sopp(0x0A, 0));
    then_arm.push(rfl_134);
    let mut else_arm = Vec::new();
    else_arm.extend(a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(130)]));
    else_arm.push(sopp(0x0A, 0));
    let mut words = Vec::new();
    words.extend(a("s_mov_b64", Some(Arg::S(6)), &[Arg::S(126)]));
    words.extend(a("s_cmp_eq_u32", None, &[Arg::S(0), Arg::Code(129)]));
    words.push(sopp(0x05, (then_arm.len() + 1) as i16)); // s_cbranch_scc1 else
    words.extend(&then_arm);
    words.push(sopp(0x02, else_arm.len() as i16)); // s_branch merge
    words.extend(&else_arm);
    words.extend(a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(6)]));
    words.extend(a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(6)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(4)), &[Arg::Code(130), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(4)), &[Arg::Lit(OUT as u32), Arg::V(4)]));
    words.extend(a("v_mov_b32", Some(Arg::V(5)), &[Arg::Lit((OUT >> 32) as u32)]));
    words.extend([0xDC70_8000, 0x007D_0000 | (2 << 8) | 4]);
    words.push(S_ENDPGM);
    let code = words_to_bytes(&words);
    let program = Program::new(&code, true).unwrap();
    let mut want = vec![0u32; 128];
    for wave in 0..2 {
        let mut start = Wave::new(0);
        start.s[usize::from(EXEC)] = u32::MAX;
        start.s[usize::from(EXEC) + 1] = u32::MAX;
        start.v[0] = std::array::from_fn(|lane| (wave * 64 + lane) as u32);
        let mut host = Zeros;
        let mut machine = Machine::new(&program, start, &mut host);
        machine.run().unwrap();
        want[wave * 64..wave * 64 + 64].copy_from_slice(&machine.wave.v[2]);
    }
    let compiled = translate_gfx10_to_spirv(&code, &all_equal_diamond_opts()).unwrap();
    let mut mem = HashMap::new();
    simt::run_workgroup(&compiled.words, 128, &mut mem);
    let got: Vec<u32> = (0..128u64).map(|lid| mem.get(&(OUT + 4 * lid)).copied().unwrap_or(0)).collect();
    assert_eq!(want, vec![u32::MAX; 128], "interpreter");
    assert_eq!(got, want, "planned SPIR-V against the interpreter");
}

#[test]
fn paired_region_ballot_cache_separates_local_and_full_consumers() {
    // Inside one divergent lane region, two ballots share the same SSA predicate (`const_bool(true)`
    // from `v_cmp_t_u32`): `s[10:11]` is consumed only locally by `v_cndmask_b32` (`is_local = true`,
    // zeroing the other half), while `vcc` (`s[106:107]`) is read after the region as full-wave
    // data (`is_local = false`). Because `s10 < s106` in `region_pending`, caching ballots by
    // `pred_val` alone let `vcc` reuse the half-local mask and zero the peer half's bits.
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let mut words = Vec::new();
    // Active lanes 0..48 so both halves of wave 0 (lo: 0..31, hi: 32..47) have set bits.
    words.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(48), Arg::V(0)]));
    // 1. Local-only ballot on `s[10:11]` with `pred_val = const_bool(true)` (VOP3 `v_cmp_t_u32` = 0x0C7).
    words.push(0xD4C7_000A);
    words.push((256 << 9) | 256);
    // 2. Local consumer of `s[10:11]` inside the same region.
    words.push(0xD501_0003); // v_cndmask_b32 v3, v1, v2, s[10:11]
    words.push((10 << 18) | (258 << 9) | 257);
    // 3. Full-wave ballot on `vcc` (`s[106:107]`) with the same `pred_val = const_bool(true)`.
    words.push(0xD4C7_006A);
    words.push((256 << 9) | 256);
    // 4. Full-wave data reads of `vcc_lo` / `vcc_hi` after the region closes.
    words.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::S(106)]));
    words.extend(a("v_mov_b32", Some(Arg::V(5)), &[Arg::S(107)]));
    // Store `(v4, v5)` for lane `v0` at `OUT + v0 * 8`.
    words.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(131), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    words.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
    words.extend([0xDC70_8000, 0x007D_0406]); // global_store_dword v[6:7], v4, off
    words.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Code(132), Arg::V(6)]));
    words.extend([0xDC70_8000, 0x007D_0506]); // global_store_dword v[6:7], v5, off
    words.push(S_ENDPGM);

    let code = words_to_bytes(&words);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        workgroup_size: [128, 1, 1],
        vgprs: 8,
        target: paired_target(),
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());

    let mut mem = HashMap::new();
    simt::run_workgroup(&compiled.words, 128, &mut mem);
    // Lane 0 (low half) must observe both halves of the full wave0 ballot (`0..48`).
    assert_eq!(mem[&OUT], 0xFFFF_FFFF, "lane 0 vcc_lo");
    assert_eq!(mem[&(OUT + 4)], 0x0000_FFFF, "lane 0 vcc_hi (peer half must not be zeroed)");
    // Lane 32 (high half) must likewise observe both halves of wave0.
    assert_eq!(mem[&(OUT + 32 * 8)], 0xFFFF_FFFF, "lane 32 vcc_lo (peer half must not be zeroed)");
    assert_eq!(mem[&(OUT + 32 * 8 + 4)], 0x0000_FFFF, "lane 32 vcc_hi");
}

#[test]
fn paired_coop_region_breaks_before_ds_append_and_validates() {
    // `ds_append` is excluded from LDS hazard tracking (`needs_lds_sync == false`) yet calls
    // `w64_ds_append_consume` -> `coop_yield` when paired cooperative yields split blocks.
    // `plan_region` must stop before `ds_append` so an in-region SSA `pred_val` is never live
    // across a cooperative switch-case split.
    let ds_append_v6 = [0xD800_0000u32 | (0x03E << 18), 6 << 24];
    let words = [
        0x7DA8_0088, // 0: v_cmpx_gt_u32 exec, 8, v0 (partial EXEC)
        0x7D88_0084, // 1: v_cmp_gt_u32 vcc, 4, v0 (nonconstant deferred ballot in region)
        ds_append_v6[0],
        ds_append_v6[1], // 2: ds_append v6 (must break region!)
        0xBF88_0001, // 3: s_cbranch_execz +1 -> skip s_barrier (non-uniform barrier -> coop_mode)
        0xBF8A_0000, // 4: s_barrier
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let cfg = Cfg::build(&code, true, 0).unwrap();
    assert!(
        !super::super::wave64::compute_lds_hazards(&cfg, true).0,
        "ds_append alone leaves needs_lds_sync == false"
    );
    let plan = super::super::execflow::plan_region(&cfg.blocks[0].insts, 1, true, false, false, true, true).unwrap();
    assert_eq!(
        plan.region,
        vec![1],
        "plan_region must stop before ds_append when paired wave64 is active"
    );

    let compiled = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            dispatch_threads: true,
            workgroup_size: [128, 1, 1],
            lds_bytes: 256,
            vgprs: 8,
            target: paired_target(),
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    assert!(
        count_op(&compiled.words, ops::OP_SWITCH) > 0,
        "non-uniform barrier must lower through the cooperative state machine"
    );
}

#[test]
fn single_wave_paired_w64_batches_consecutive_readfirstlanes_and_matches_interpreter() {
    use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
    struct Zeros;
    impl Host for Zeros {
        fn read(&mut self, _: u64, out: &mut [u8]) -> bool {
            out.fill(0);
            true
        }
    }

    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };

    let build_batch_shader = |min_lane: u32, with_lds_and_shared: bool| -> Vec<u8> {
        let mut words = Vec::new();
        // Divergent VGPRs seeded from lane id `v0`:
        //   v1 = lane + 10, v2 = lane + 20, v3 = lane + 30, v4 = lane + 40
        words.extend(a("v_add_nc_u32", Some(Arg::V(1)), &[Arg::V(0), Arg::Lit(10)]));
        words.extend(a("v_add_nc_u32", Some(Arg::V(2)), &[Arg::V(0), Arg::Lit(20)]));
        words.extend(a("v_add_nc_u32", Some(Arg::V(3)), &[Arg::V(0), Arg::Lit(30)]));
        words.extend(a("v_add_nc_u32", Some(Arg::V(4)), &[Arg::V(0), Arg::Lit(40)]));
        if with_lds_and_shared {
            // Touch one shared VGPR (`v8` when `opts.vgprs == 8`) and one DS op (`cfg.uses_lds`).
            words.extend(a("v_mov_b32", Some(Arg::V(8)), &[Arg::V(1)]));
            words.extend([0xD800_0000u32 | (0x0D << 18), (1 << 8)]); // ds_write_b32 v0, v1
        }
        // Narrow EXEC to `lanes >= min_lane`: exercises high-half (35), both-halves nonzero low (5),
        // and EXEC == 0 (100).
        words.extend(a("v_cmpx_ge_u32", None, &[Arg::V(0), Arg::Lit(min_lane)]));
        // 4 consecutive cross-half v_readfirstlane_b32 with s_waitcnt(0) in between -> 1 barrier.
        words.extend(a("v_readfirstlane_b32", Some(Arg::S(8)), &[Arg::V(1)]));
        words.extend(a("v_readfirstlane_b32", Some(Arg::S(9)), &[Arg::V(2)]));
        words.push(0xBF8C_0000); // s_waitcnt 0
        words.extend(a("v_readfirstlane_b32", Some(Arg::S(10)), &[Arg::V(3)]));
        words.extend(a("v_readfirstlane_b32", Some(Arg::S(11)), &[Arg::V(4)]));
        // Restore EXEC = -1 so all lanes pack and store `v5`.
        words.extend(a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]));
        words.extend(a("s_lshl_b32", Some(Arg::S(12)), &[Arg::S(9), Arg::Code(128 + 8)]));
        words.extend(a("s_or_b32", Some(Arg::S(12)), &[Arg::S(12), Arg::S(8)]));
        words.extend(a("s_lshl_b32", Some(Arg::S(13)), &[Arg::S(10), Arg::Code(128 + 16)]));
        words.extend(a("s_or_b32", Some(Arg::S(12)), &[Arg::S(12), Arg::S(13)]));
        words.extend(a("s_lshl_b32", Some(Arg::S(14)), &[Arg::S(11), Arg::Code(128 + 24)]));
        words.extend(a("s_or_b32", Some(Arg::S(12)), &[Arg::S(12), Arg::S(14)]));
        words.extend(a("v_mov_b32", Some(Arg::V(5)), &[Arg::S(12)]));
        words.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(130), Arg::V(0)]));
        words.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
        words.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
        words.extend([0xDC70_8000, 0x007D_0506]); // global_store_dword v[6:7], v5, off
        words.push(S_ENDPGM);
        words_to_bytes(&words)
    };

    let run_interp = |code: &[u8], threads: usize| -> Vec<u32> {
        let program = Program::new(code, true).unwrap();
        let mut want = vec![0u32; threads];
        for wave in 0..(threads / 64) {
            let mut start = Wave::new(0);
            start.s[usize::from(EXEC)] = u32::MAX;
            start.s[usize::from(EXEC) + 1] = u32::MAX;
            start.v[0] = std::array::from_fn(|lane| (wave * 64 + lane) as u32);
            let mut host = Zeros;
            let mut machine = Machine::new(&program, start, &mut host);
            machine.run().unwrap();
            want[wave * 64..wave * 64 + 64].copy_from_slice(&machine.wave.v[5]);
        }
        want
    };

    let base_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        workgroup_size: [64, 1, 1],
        vgprs: 8,
        target: paired_target(),
        ..ShaderOptions::default()
    };

    // 1. Single-wave cases against the interpreter: high-half (35), both halves nonzero low (5),
    //    and EXEC == 0 (100).
    for min_lane in [35u32, 5u32, 100u32] {
        let code = build_batch_shader(min_lane, false);
        let want = run_interp(&code, 64);
        let compiled = translate_gfx10_to_spirv(&code, &base_opts).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        assert_eq!(
            count_op(&compiled.words, ops::OP_CONTROL_BARRIER),
            2,
            "min_lane={min_lane}: 4 consecutive single-wave v_readfirstlane_b32s should share 1 barrier (plus 1 for v_cmpx)"
        );
        let mut mem = HashMap::new();
        simt::run_workgroup(&compiled.words, 64, &mut mem);
        let got: Vec<u32> = (0..64u64).map(|lane| mem[&(OUT + 4 * lane)]).collect();
        assert_eq!(got, want, "min_lane={min_lane}: batched SPIR-V must match interpreter");
    }

    // 2. Multi-wave 128-thread run (`needs_sync == true`) keeps scalar_stride == 1 and matches
    //    the interpreter across both waves.
    {
        let code = build_batch_shader(35, false);
        let want = run_interp(&code, 128);
        let mut multi_opts = base_opts.clone();
        multi_opts.workgroup_size = [128, 1, 1];
        let compiled = translate_gfx10_to_spirv(&code, &multi_opts).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        let mut mem = HashMap::new();
        simt::run_workgroup(&compiled.words, 128, &mut mem);
        let got: Vec<u32> = (0..128u64).map(|lane| mem[&(OUT + 4 * lane)]).collect();
        assert_eq!(got, want, "128-thread multi-wave run must match interpreter");
    }

    // 3. Flush-hazard cases against the interpreter: duplicate destination, reading a pending
    //    SGPR as a `v_readfirstlane_b32` source, reading a pending SGPR in SALU mid-run, and a
    //    `v_cmpx` EXEC-change flush between consecutive `v_readfirstlane_b32`s.
    {
        let mut words = Vec::new();
        words.extend(a("v_add_nc_u32", Some(Arg::V(1)), &[Arg::V(0), Arg::Lit(10)]));
        words.extend(a("v_add_nc_u32", Some(Arg::V(2)), &[Arg::V(0), Arg::Lit(20)]));
        words.extend(a("v_add_nc_u32", Some(Arg::V(3)), &[Arg::V(0), Arg::Lit(30)]));
        words.extend(a("v_cmpx_ge_u32", None, &[Arg::V(0), Arg::Lit(35)]));
        // Duplicate destination `s8`: second write supersedes the first in the pending batch.
        words.extend(a("v_readfirstlane_b32", Some(Arg::S(8)), &[Arg::V(1)]));
        words.extend(a("v_readfirstlane_b32", Some(Arg::S(8)), &[Arg::V(2)]));
        // Reading pending `s8` as a `v_readfirstlane_b32` source must flush `s8` first.
        words.extend(a("v_readfirstlane_b32", Some(Arg::S(9)), &[Arg::S(8)]));
        // Narrow EXEC further (`lanes >= 40`) -> must flush `s9` before EXEC changes!
        words.extend(a("v_cmpx_ge_u32", None, &[Arg::V(0), Arg::Lit(40)]));
        // Batch under new EXEC, then read pending `s10` mid-run via SALU.
        words.extend(a("v_readfirstlane_b32", Some(Arg::S(10)), &[Arg::V(3)]));
        words.extend(a("s_add_u32", Some(Arg::S(11)), &[Arg::S(10), Arg::Code(129)]));
        words.extend(a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]));
        words.extend(a("s_lshl_b32", Some(Arg::S(12)), &[Arg::S(9), Arg::Code(128 + 8)]));
        words.extend(a("s_or_b32", Some(Arg::S(12)), &[Arg::S(12), Arg::S(8)]));
        words.extend(a("s_lshl_b32", Some(Arg::S(13)), &[Arg::S(11), Arg::Code(128 + 16)]));
        words.extend(a("s_or_b32", Some(Arg::S(12)), &[Arg::S(12), Arg::S(13)]));
        words.extend(a("v_mov_b32", Some(Arg::V(5)), &[Arg::S(12)]));
        words.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(130), Arg::V(0)]));
        words.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
        words.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
        words.extend([0xDC70_8000, 0x007D_0506]);
        words.push(S_ENDPGM);

        let code = words_to_bytes(&words);
        let want = run_interp(&code, 64);
        let compiled = translate_gfx10_to_spirv(&code, &base_opts).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        let mut mem = HashMap::new();
        simt::run_workgroup(&compiled.words, 64, &mut mem);
        let got: Vec<u32> = (0..64u64).map(|lane| mem[&(OUT + 4 * lane)]).collect();
        assert_eq!(got, want, "dup-dst / pending-src / v_cmpx flush must match interpreter");
    }

    // 4. LDS stride budget checks:
    //    (a) Implicit-max LDS (`cfg.uses_lds && opts.lds_bytes == 0`) must stay at stride 1 so
    //        guest-visible LDS is not shrunk.
    //    (b) Explicit LDS + shared-VGPR row (128 B) + sink (4 B) + base scratch (8 B + 16 B ballot)
    //        near the 49,152 B cap must stay at stride 1 and never exceed `lds_limits.compute`.
    {
        let code = build_batch_shader(35, true);
        let mut implicit_opts = base_opts.clone();
        implicit_opts.target.lds_limits.compute = 49_152;
        implicit_opts.lds_bytes = 0;
        let implicit = translate_gfx10_to_spirv(&code, &implicit_opts).unwrap();
        assert_spirv_valid(&implicit.as_bytes());
        assert_eq!(
            count_op(&implicit.words, ops::OP_CONTROL_BARRIER),
            5,
            "implicit-max LDS must keep scalar_stride=1 (4 individual barriers + 1 v_cmpx)"
        );

        let mut shared_tight_opts = base_opts.clone();
        shared_tight_opts.target.lds_limits.compute = 49_152;
        // 48,992 B explicit LDS + 4 B sink + 128 B shared VGPR (v8) + 16 B ballot + 8 B scalar = 49,148 B.
        // Growing scalar_stride to 2 would add +8 B -> 49,156 B > 49,152 B.
        shared_tight_opts.lds_bytes = 48_992;
        let tight = translate_gfx10_to_spirv(&code, &shared_tight_opts).unwrap();
        assert_spirv_valid(&tight.as_bytes());
        assert_eq!(
            count_op(&tight.words, ops::OP_CONTROL_BARRIER),
            5,
            "explicit LDS + shared VGPR + sink near cap must keep scalar_stride=1"
        );
    }
}

#[test]
fn branchless_lane_region_defers_selects_and_preserves_inactive_lanes() {
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let mut words = Vec::new();
    // Seed sentinel values in v3 (untouched until v_swap_b32), v4, v5, v6, v7 across all 32 lanes.
    words.extend(a("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit(0x5555_0000)]));
    words.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0x1111_0000)]));
    words.extend(a("v_mov_b32", Some(Arg::V(5)), &[Arg::Lit(0x2222_0000)]));
    words.extend(a("v_mov_b32", Some(Arg::V(6)), &[Arg::Lit(0x3333_0000)]));
    words.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit(0x4444_0000)]));
    // Activate lanes 0..16 only (lanes 16..31 inactive).
    words.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(16), Arg::V(0)]));
    // 7-write VALU region (> old MAX_MASKED_WRITES=4) exercising:
    // - repeated writes to v4 (1 deferred select instead of 3),
    // - v_cmp reading speculatively written v4 + v_cndmask into v6 + observed VCC mask,
    // - dead scratch v7 overwritten unconditionally after EXEC restore,
    // - v_swap_b32 swapping v4 with otherwise-unwritten v3 (isolating second-operand tracking).
    words.extend(a("v_add_nc_u32", Some(Arg::V(4)), &[Arg::Lit(10), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(4)), &[Arg::Lit(20), Arg::V(4)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(4)), &[Arg::Lit(30), Arg::V(4)]));
    words.extend(a("v_cmp_lt_u32", None, &[Arg::Lit(65), Arg::V(4)]));
    words.extend(a("v_cndmask_b32", Some(Arg::V(6)), &[Arg::Code(135), Arg::V(4), Arg::Code(106)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(7)), &[Arg::V(0), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(5)), &[Arg::Lit(100), Arg::V(7)]));
    words.extend(a("v_swap_b32", Some(Arg::V(4)), &[Arg::V(3)]));
    // Restore full EXEC and kill v7 unconditionally; read VCC into v7 to observe EXEC masking.
    words.extend(a("s_mov_b32", Some(Arg::S(126)), &[Arg::Lit(0xFFFF_FFFF)]));
    words.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::S(106)]));
    // Store v3, v4, v5, v6, v7 (vcc_lo) per lane at OUT + lane * 32.
    words.extend(a("v_lshlrev_b32", Some(Arg::V(8)), &[Arg::Code(133), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32), Arg::V(8)]));
    words.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((OUT >> 32) as u32)]));
    for (idx, reg) in [3u32, 4, 5, 6, 7].into_iter().enumerate() {
        if idx > 0 {
            words.extend(a("v_add_nc_u32", Some(Arg::V(8)), &[Arg::Code(132), Arg::V(8)]));
        }
        words.extend([0xDC70_8000, 0x007D_0008 | (reg << 8)]);
    }
    words.push(S_ENDPGM);

    let code = words_to_bytes(&words);
    let target = Target {
        nvidia_shapes: true,
        flushes_f32_denormals: false,
        ..Target::default()
    };
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        vgprs: 10,
        target,
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let base_opts = ShaderOptions {
        target: Target {
            nvidia_shapes: false,
            ..opts.target
        },
        ..opts.clone()
    };
    let base_compiled = translate_gfx10_to_spirv(&code, &base_opts).unwrap();
    let merges_nv = count_op(&compiled.words, ops::OP_SELECTION_MERGE);
    let merges_base = count_op(&base_compiled.words, ops::OP_SELECTION_MERGE);
    assert!(
        merges_nv < merges_base,
        "expected branchless EXEC region to eliminate selection merge (nv={merges_nv}, base={merges_base})"
    );

    let mut mem = HashMap::new();
    simt::run_workgroup(&compiled.words, 32, &mut mem);
    // Active lanes 6..16 have lane+60 > 65; inactive lanes 16..31 must NOT set VCC bits.
    let want_vcc: u32 = (6..16).fold(0u32, |m, l| m | (1u32 << l));
    for lane in 0..32u32 {
        let base = OUT + u64::from(lane) * 32;
        let got_v3 = mem[&base];
        let got_v4 = mem[&(base + 4)];
        let got_v5 = mem[&(base + 8)];
        let got_v6 = mem[&(base + 12)];
        let got_vcc = mem[&(base + 16)];
        assert_eq!(got_vcc, want_vcc, "lane {lane} observed VCC must mask out inactive lanes");
        if lane < 16 {
            let want_sum = lane + 60;
            let want_v5 = 100 + lane * 2;
            let want_v6 = if want_sum > 65 { want_sum } else { 7 };
            // v4 (want_sum) and v3 (0x5555_0000) were swapped by v_swap_b32.
            assert_eq!(got_v3, want_sum, "active lane {lane} v3");
            assert_eq!(got_v4, 0x5555_0000, "active lane {lane} v4");
            assert_eq!(got_v5, want_v5, "active lane {lane} v5");
            assert_eq!(got_v6, want_v6, "active lane {lane} v6");
        } else {
            assert_eq!(got_v3, 0x5555_0000, "inactive lane {lane} v3 (v_swap_b32 2nd op) must keep pre-region value");
            assert_eq!(got_v4, 0x1111_0000, "inactive lane {lane} v4 must keep pre-region value");
            assert_eq!(got_v5, 0x2222_0000, "inactive lane {lane} v5 must keep pre-region value");
            assert_eq!(got_v6, 0x3333_0000, "inactive lane {lane} v6 must keep pre-region value");
        }
    }

    // Also verify `fused_grouping = true` inside a branchless region with LIVE results stored out:
    // two independent `v_fma_f32` writes under partial EXEC must share one fused-group selection merge.
    let mut fma_words = Vec::new();
    fma_words.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(16), Arg::V(0)]));
    fma_words.extend(a("v_fma_f32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2), Arg::V(3)]));
    fma_words.extend(a("v_fma_f32", Some(Arg::V(5)), &[Arg::V(2), Arg::V(3), Arg::V(1)]));
    fma_words.extend(a("s_mov_b32", Some(Arg::S(126)), &[Arg::Lit(0xFFFF_FFFF)]));
    fma_words.extend(a("v_mov_b32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32)]));
    fma_words.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((OUT >> 32) as u32)]));
    fma_words.extend([0xDC70_8000, 0x007D_0408]);
    fma_words.extend([0xDC70_8000, 0x007D_0508]);
    fma_words.push(S_ENDPGM);
    let fma_compiled = translate_gfx10_to_spirv(&words_to_bytes(&fma_words), &opts).unwrap();
    assert_spirv_valid(&fma_compiled.as_bytes());
    let fma_base = translate_gfx10_to_spirv(&words_to_bytes(&fma_words), &base_opts).unwrap();
    // Both `v_fma_f32`s share 1 fused-group merge; branchless eliminates the EXEC region merge too.
    assert_eq!(
        count_op(&fma_compiled.words, ops::OP_SELECTION_MERGE) + 1,
        count_op(&fma_base.words, ops::OP_SELECTION_MERGE),
        "branchless region with live v_fma_f32 writes must share one fused-group merge and omit the EXEC branch"
    );
}

#[test]
fn branchless_lane_region_rejects_hoisted_ds_swizzle_and_preserves_inactive_lanes() {
    // `ds_swizzle_b32` between two lane VALU ops is placed in `plan.hoisted` by `plan_region`.
    // The branchless path must bail out so `v5` is not overwritten on inactive lanes.
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    // ds_swizzle_b32 v5, v0 offset:0x8000 (DS opcode 0x35, vd=5, addr=v0 -> qdmode lane 0 = lane & !3)
    let ds_swizzle_v5_v0 = [0xD800_8000u32 | (0x35 << 18), 5 << 24];
    let mut words = Vec::new();
    words.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0x1111_0000)]));
    words.extend(a("v_mov_b32", Some(Arg::V(5)), &[Arg::Lit(0x5555_5555)]));
    words.extend(a("v_mov_b32", Some(Arg::V(6)), &[Arg::Lit(0x6666_0000)]));
    words.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(16), Arg::V(0)]));
    words.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(129)])); // 1
    words.extend(ds_swizzle_v5_v0);
    words.extend(a("v_mov_b32", Some(Arg::V(6)), &[Arg::Code(130)])); // 2
    words.extend(a("s_mov_b32", Some(Arg::S(126)), &[Arg::Lit(0xFFFF_FFFF)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(8)), &[Arg::Code(130), Arg::V(0)])); // lane * 4
    words.extend(a("v_add_nc_u32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32), Arg::V(8)]));
    words.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((OUT >> 32) as u32)]));
    words.extend([0xDC70_8000, 0x007D_0508]); // store v5
    words.push(S_ENDPGM);

    let swizzle_code = words_to_bytes(&words);
    let cfg = Cfg::build(&swizzle_code, false, 0).unwrap();
    let plan = super::super::execflow::plan_region(&cfg.blocks[0].insts, 4, false, false, false, false, false)
        .expect("plan_region must cover the v_mov + ds_swizzle + v_mov span");
    assert_eq!(
        plan.hoisted,
        vec![5],
        "ds_swizzle_b32 must be in plan.hoisted so this test exercises hoisted-op rejection"
    );
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        vgprs: 10,
        target: Target {
            nvidia_shapes: true,
            ..Target::default()
        },
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&swizzle_code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let mut mem = HashMap::new();
    simt::run_workgroup(&compiled.words, 32, &mut mem);
    for lane in 0..32u32 {
        let got = mem[&(OUT + u64::from(lane) * 4)];
        if lane < 16 {
            assert_eq!(got, lane & !3, "active lane {lane} v5 from ds_swizzle_b32 offset:0x8000");
        } else {
            assert_eq!(got, 0x5555_5555, "inactive lane {lane} v5 must not be clobbered by hoisted ds_swizzle_b32");
        }
    }
}

#[test]
fn paired_wave64_fma_mix_f32_followed_by_readlane_yield_validates() {
    // Under paired wave64 with cooperative yields (`dispatch_threads=true` + non-uniform barrier)
    // and software f32 flushing, an unclamped `v_fma_mix_f32` (`opsel_hi = 001`) followed by an
    // unrelated `v_readlane_b32 s4, v5, s0` must not leave an open `fused_group` across the
    // `coop_yield` switch split (otherwise closing the group later references pre-yield SSA IDs).
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg], mods: Mods| {
        assemble(name, dst, src, mods).unwrap()
    };
    let mut target = paired_target();
    target.nvidia_shapes = true;
    target.flushes_f32_denormals = false;
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        dispatch_threads: true,
        workgroup_size: [128, 1, 1],
        vgprs: 10,
        target,
        ..ShaderOptions::default()
    };
    let mut words = Vec::new();
    words.extend(a(
        "v_fma_mix_f32",
        Some(Arg::V(4)),
        &[Arg::V(0), Arg::V(1), Arg::V(2)],
        Mods { opsel_hi: 0b001, ..Mods::default() },
    ));
    // v_readlane_b32 s4, v5, s0 (VOP3 op=0x360, sdst=4, src0=v5(261), src1=s0(0))
    words.extend([0xD500_0000u32 | (0x360 << 16) | 4, 261u32]);
    words.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(48), Arg::V(0)], Mods::default()));
    words.push(0xBF88_0001); // s_cbranch_execz +1 -> skip s_barrier
    words.push(0xBF8A_0000); // s_barrier
    words.extend(a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)], Mods::default()));
    words.extend(a("v_mov_b32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32)], Mods::default()));
    words.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()));
    words.extend(a("v_mov_b32", Some(Arg::V(6)), &[Arg::S(4)], Mods::default()));
    words.extend([0xDC70_8000, 0x007D_0408]);
    words.extend([0xDC70_8004, 0x007D_0608]);
    words.push(S_ENDPGM);
    let compiled = translate_gfx10_to_spirv(&words_to_bytes(&words), &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    assert!(
        count_op(&compiled.words, ops::OP_SWITCH) > 0,
        "test must exercise the cooperative state machine"
    );
}

#[test]
fn branchless_lane_region_bails_out_on_coop_yield_sgpr_and_hoisted_ds_ops() {
    // Under paired wave64 with cooperative yields (`dispatch_threads=true` + non-uniform barrier)
    // and software f32 flushing, live `v4`/`v5` + an open `v_fma_f32` fused group + a full-mask
    // `v_cmp` (Case 1) or a hoisted `ds_bpermute_b32` (Case 2) must bail out of the deferred
    // branchless path so neither `saved_vals` nor `fused_group` crosses a `coop_yield` switch split.
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let mut target = paired_target();
    target.nvidia_shapes = true;
    target.flushes_f32_denormals = false;
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        dispatch_threads: true,
        workgroup_size: [128, 1, 1],
        vgprs: 10,
        target,
        ..ShaderOptions::default()
    };

    // Case 1: full-mask `v_cmp` (consumed via `v_mov_b32` of `vcc_hi`) + live `v4`/`v5`.
    let mut case1 = Vec::new();
    case1.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(48), Arg::V(0)]));
    case1.extend(a("v_fma_f32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2), Arg::V(3)]));
    case1.extend(a("v_cmp_gt_u32", None, &[Arg::V(0), Arg::Lit(8)]));
    case1.extend(a("v_add_nc_u32", Some(Arg::V(5)), &[Arg::V(0), Arg::Code(129)]));
    case1.extend(a("v_mov_b32", Some(Arg::V(6)), &[Arg::S(107)])); // full-mask consumer of vcc_hi
    case1.push(0xBF88_0001); // s_cbranch_execz +1 -> skip s_barrier
    case1.push(0xBF8A_0000); // s_barrier
    case1.extend(a("v_mov_b32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32)]));
    case1.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((OUT >> 32) as u32)]));
    case1.extend([0xDC70_8000, 0x007D_0408]);
    case1.extend([0xDC70_8000, 0x007D_0508]);
    case1.extend([0xDC70_8000, 0x007D_0608]);
    case1.push(S_ENDPGM);
    let c1 = translate_gfx10_to_spirv(&words_to_bytes(&case1), &opts).unwrap();
    assert_spirv_valid(&c1.as_bytes());
    assert!(count_op(&c1.words, ops::OP_SWITCH) > 0, "case 1 must use cooperative state machine");

    // Case 2: hoisted `ds_bpermute_b32` (DS op 0xB3, vd=6, addr=v0, data0=v1) between lane VALUs
    // with `v4` seeded before narrowing `EXEC` and `EXEC` restored before distinct stores so an
    // inactive-lane snapshot of `v4` would be live across the yield if the hoist guard were removed.
    let ds_bpermute_v6_v0_v1 = [0xD800_0000u32 | (0xB3 << 18), (6 << 24) | (1 << 8)];
    let mut case2 = Vec::new();
    case2.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::V(0)]));
    case2.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(48), Arg::V(0)]));
    case2.extend(a("v_fma_f32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2), Arg::V(3)]));
    case2.extend(ds_bpermute_v6_v0_v1);
    case2.extend(a("v_add_nc_u32", Some(Arg::V(5)), &[Arg::V(0), Arg::Code(129)]));
    case2.extend(a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)])); // exec = -1
    case2.push(0xBF88_0001);
    case2.push(0xBF8A_0000);
    case2.extend(a("v_mov_b32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32)]));
    case2.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((OUT >> 32) as u32)]));
    case2.extend([0xDC70_8000, 0x007D_0408]); // offset 0
    case2.extend([0xDC70_8004, 0x007D_0508]); // offset 4
    case2.extend([0xDC70_8008, 0x007D_0608]); // offset 8
    case2.push(S_ENDPGM);
    let c2 = translate_gfx10_to_spirv(&words_to_bytes(&case2), &opts).unwrap();
    assert_spirv_valid(&c2.as_bytes());
    assert!(count_op(&c2.words, ops::OP_SWITCH) > 0, "case 2 must use cooperative state machine");

    // Case 3: hoisted `s_wqm_b64 s[8:9], exec` (Sop1 ballot producer that yields via `coop_sync_1`)
    // inside a deferred lane region must also bail out when `coop_splits` is active.
    let mut case3 = Vec::new();
    case3.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::V(0)]));
    case3.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(48), Arg::V(0)]));
    case3.extend(a("v_fma_f32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2), Arg::V(3)]));
    case3.extend(a("s_wqm_b64", Some(Arg::S(8)), &[Arg::S(126)]));
    case3.extend(a("v_mov_b32", Some(Arg::V(5)), &[Arg::S(9)]));
    case3.extend(a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)])); // exec = -1
    case3.push(0xBF88_0001);
    case3.push(0xBF8A_0000);
    case3.extend(a("v_mov_b32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32)]));
    case3.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((OUT >> 32) as u32)]));
    case3.extend([0xDC70_8000, 0x007D_0408]); // offset 0
    case3.extend([0xDC70_8004, 0x007D_0508]); // offset 4
    case3.push(S_ENDPGM);
    let case3_bytes = words_to_bytes(&case3);
    let cfg3 = Cfg::build(&case3_bytes, true, 0).unwrap();
    let plan3 = super::super::execflow::plan_region(&cfg3.blocks[0].insts, 2, true, false, false, true, true)
        .expect("plan_region must cover v_fma + s_wqm_b64 + v_mov");
    assert!(
        plan3.hoisted.iter().any(|&h| cfg3.blocks[0].insts[h].name() == Some("s_wqm_b64")),
        "s_wqm_b64 must be in plan.hoisted so case 3 exercises Sop1 yield rejection"
    );
    let c3 = translate_gfx10_to_spirv(&case3_bytes, &opts).unwrap();
    assert_spirv_valid(&c3.as_bytes());
    assert!(count_op(&c3.words, ops::OP_SWITCH) > 0, "case 3 must use cooperative state machine");
}

fn interpret_wave_v(
    code: &[u8],
    wave64: bool,
    threads: usize,
    in_words: &[(u64, u32)],
    out_vregs: &[usize],
) -> Vec<Vec<u32>> {
    use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
    struct MemHost<'a>(&'a [(u64, u32)]);
    impl Host for MemHost<'_> {
        fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
            out.fill(0);
            for (i, chunk) in out.chunks_mut(4).enumerate() {
                let a = addr + (i as u64) * 4;
                if let Some(&(_, w)) = self.0.iter().find(|&&(k, _)| k == a) {
                    let bytes = w.to_le_bytes();
                    chunk.copy_from_slice(&bytes[..chunk.len()]);
                }
            }
            true
        }
        fn writable(&mut self, _: u64, _: usize) -> bool {
            true
        }
    }
    let width = if wave64 { 64 } else { 32 };
    let waves = threads.div_ceil(width);
    let program = Program::new(code, wave64).unwrap();
    let mut results: Vec<Vec<u32>> = out_vregs.iter().map(|_| vec![0u32; threads]).collect();
    for wave in 0..waves {
        let mut start = Wave::new(0);
        start.s[usize::from(EXEC)] = u32::MAX;
        if wave64 {
            start.s[usize::from(EXEC) + 1] = u32::MAX;
        }
        for (lane, dst) in start.v[0].iter_mut().enumerate().take(width) {
            *dst = (wave * width + lane) as u32;
        }
        let mut host = MemHost(in_words);
        let mut machine = Machine::new(&program, start, &mut host);
        machine.run().unwrap();
        for (slot, &vreg) in out_vregs.iter().enumerate() {
            for (lane, &val) in machine.wave.v[vreg].iter().enumerate().take(width) {
                let tid = wave * width + lane;
                if tid < threads {
                    results[slot][tid] = val;
                }
            }
        }
    }
    results
}

#[test]
fn wave32_lane_bool_elides_ballots_salu_masks_and_carry_chains_under_exec_change() {
    // Under narrowed EXEC (`lane < 20`), build compound boolean masks via `v_cmp_*` + `s_and_b32`
    // + `s_andn2_b32(exec, ...)` + `v_cndmask_b32` after restoring full EXEC, plus a 64-bit
    // `v_add_co_u32` -> `v_add_co_ci_u32` carry chain. None of these masks are read as scalar
    // data or live at `s_endpgm`, so all of their ballots and inverse ballots must vanish under
    // `nvidia_shapes: true` while matching the GFX10 interpreter bit-for-bit.
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let mut words = Vec::new();
    // Narrow EXEC to lanes 0..20.
    words.extend(a("v_cmpx_gt_u32", None, &[Arg::Code(128 + 20), Arg::V(0)]));
    // s4 = (lane >= 4) & exec, s5 = (lane < 12) & exec -> s6 = s4 & s5 (4..12)
    words.extend(a("v_cmp_ge_u32", Some(Arg::S(4)), &[Arg::V(0), Arg::Code(128 + 4)]));
    words.extend(a("v_cmp_lt_u32", Some(Arg::S(5)), &[Arg::V(0), Arg::Code(128 + 12)]));
    words.extend(a("s_and_b32", Some(Arg::S(6)), &[Arg::S(4), Arg::S(5)]));
    // s7 = exec & !s6 (active lanes 0..4 and 12..20; inactive lanes 20..32 stay 0!)
    words.extend(a("s_andn2_b32", Some(Arg::S(7)), &[Arg::S(126), Arg::S(6)]));
    // Restore full EXEC = -1 before consuming s6 and s7 via v_cndmask_b32.
    words.extend(a("s_mov_b32", Some(Arg::S(126)), &[Arg::Code(193)]));
    words.extend(a("v_mov_b32", Some(Arg::V(6)), &[Arg::Lit(200)]));
    words.extend(a("v_cndmask_b32", Some(Arg::V(1)), &[Arg::Code(128 + 10), Arg::Code(128 + 20), Arg::S(6)]));
    words.extend(a("v_cndmask_b32", Some(Arg::V(2)), &[Arg::Code(128 + 50), Arg::V(6), Arg::S(7)]));
    // 64-bit carry chain: (0xFFFF_FFE0 + lane) + 0x10 carries for lane >= 16.
    words.extend(a("v_add_nc_u32", Some(Arg::V(3)), &[Arg::Lit(0xFFFF_FFE0), Arg::V(0)]));
    // VOP3 v_add_co_u32 v3, s8, v3, 16 (op=0x30F, vd=3, sdst=8, src0=v3(259), src1=144(16))
    words.extend([0xD70F_0803, (144 << 9) | 259]);
    // VOP3 v_add_co_ci_u32 v4, vcc_lo, 0, 5, s8 (op=0x128, vd=4, sdst=106, src0=128(0), src1=133(5), src2=8)
    words.extend([0xD528_6A04, (8 << 18) | (133 << 9) | 128]);
    // Pack v1 + v2 + (v4 << 16) and store at OUT + lane * 4.
    words.extend(a("v_lshlrev_b32", Some(Arg::V(4)), &[Arg::Code(128 + 16), Arg::V(4)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(1)), &[Arg::V(1), Arg::V(2)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(1)), &[Arg::V(1), Arg::V(4)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(8)), &[Arg::Code(130), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32), Arg::V(8)]));
    words.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((OUT >> 32) as u32)]));
    words.extend([0xDC70_8000, 0x007D_0108]);
    words.push(S_ENDPGM);

    let code = words_to_bytes(&words);
    let want = interpret_wave_v(&code, false, 32, &[], &[1]);
    let base_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        vgprs: 10,
        target: Target {
            nvidia_shapes: false,
            ..Target::default()
        },
        ..ShaderOptions::default()
    };
    let nv_opts = ShaderOptions {
        target: Target {
            nvidia_shapes: true,
            ..base_opts.target
        },
        ..base_opts.clone()
    };
    let base = translate_gfx10_to_spirv(&code, &base_opts).unwrap();
    let nv = translate_gfx10_to_spirv(&code, &nv_opts).unwrap();
    assert_spirv_valid(&nv.as_bytes());
    // Only the initial EXEC ballot + `v_cmpx_gt_u32` need ballots; all 4 lane-only masks vanish.
    assert!(
        count_op(&nv.words, ops::OP_GROUP_NON_UNIFORM_BALLOT) + 4
            <= count_op(&base.words, ops::OP_GROUP_NON_UNIFORM_BALLOT),
        "elided v_cmp/carry chain must drop at least 4 ballots (nv={}, base={})",
        count_op(&nv.words, ops::OP_GROUP_NON_UNIFORM_BALLOT),
        count_op(&base.words, ops::OP_GROUP_NON_UNIFORM_BALLOT)
    );
    assert!(
        count_op(&nv.words, ops::OP_GROUP_NON_UNIFORM_INVERSE_BALLOT) + 3
            <= count_op(&base.words, ops::OP_GROUP_NON_UNIFORM_INVERSE_BALLOT),
        "cached lane bools must drop all 3 consumer inverse ballots"
    );

    let mut mem = HashMap::new();
    simt::run_workgroup(&nv.words, 32, &mut mem);
    let got: Vec<u32> = (0..32u64).map(|lane| mem[&(OUT + lane * 4)]).collect();
    assert_eq!(got, want[0], "wave32 lane-bool chain diverged from GFX10 interpreter");
}

#[test]
fn paired_intra_half_permute_swizzle_and_permlane_match_interpreter() {
    use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
    struct Sink;
    impl Host for Sink {
        fn read(&mut self, _: u64, out: &mut [u8]) -> bool {
            out.fill(0);
            true
        }
    }

    const OUT: u64 = 0x2000_0000;
    const EXEC_LO: u32 = 0x3355_0F0F;
    const EXEC_HI: u32 = !EXEC_LO;

    let mut words: Vec<u32> = Vec::new();
    // Save full EXEC and set distinct per-lane payloads + intra-half addresses whose bit 5
    // crosses halves if masked by 63 instead of GFX10.3's 31-lane per-half mask.
    words.extend(op("s_mov_b64", Some(Arg::S(6)), &[Arg::S(126)]));
    words.extend(op("s_mov_b32", Some(Arg::S(8)), &[Arg::Lit(0x0123_4567)]));
    words.extend(op("s_mov_b32", Some(Arg::S(9)), &[Arg::Lit(0x89AB_CDEF)]));
    words.extend(op("v_add_nc_u32", Some(Arg::V(1)), &[Arg::Lit(0x1000), Arg::V(0)]));
    // v2 = (v0 ^ 0x23) << 2  (ds_bpermute_b32 address with bit 5 flipped across halves)
    words.extend(op("v_xor_b32", Some(Arg::V(2)), &[Arg::Lit(0x23), Arg::V(0)]));
    words.extend(op("v_lshlrev_b32", Some(Arg::V(2)), &[Arg::Code(130), Arg::V(2)]));
    // v3 = ((v0 ^ 0x22) & 0x3E) << 2  (ds_permute_b32 address with collisions and bit 5 flipped)
    words.extend(op("v_xor_b32", Some(Arg::V(3)), &[Arg::Lit(0x22), Arg::V(0)]));
    words.extend(op("v_and_b32", Some(Arg::V(3)), &[Arg::Lit(0x3E), Arg::V(3)]));
    words.extend(op("v_lshlrev_b32", Some(Arg::V(3)), &[Arg::Code(130), Arg::V(3)]));
    for dst in 6u8..=12 {
        words.extend(op("v_or_b32", Some(Arg::V(dst)), &[Arg::Lit(0xDEAD_0000), Arg::V(0)]));
    }

    // Asymmetric divergent EXEC (`EXEC_HI == !EXEC_LO`) so reading `EXEC_LO` in lanes 32..63
    // flips every single active/inactive source decision in the upper half.
    words.extend(op("s_mov_b32", Some(Arg::S(126)), &[Arg::Lit(EXEC_LO)]));
    words.extend(op("s_mov_b32", Some(Arg::S(127)), &[Arg::Lit(EXEC_HI)]));

    // 0: ds_bpermute_b32 v6, v2, v1 offset:4
    words.extend([0xD800_0000 | (0x0B3 << 18) | 4, 2 | (1 << 8) | (6 << 24)]);
    // 1: ds_permute_b32 v7, v3, v1
    words.extend([0xD800_0000 | (0x0B2 << 18), 3 | (1 << 8) | (7 << 24)]);
    // 2: ds_swizzle_b32 v8, v1 offset:0x801B (quad reverse)
    words.extend([0xD800_0000 | (0x035 << 18) | 0x801B, 1 | (8 << 24)]);
    // 3: ds_swizzle_b32 v9, v1 offset:0x1C1F (bitmode lane ^ 7 within 32-lane half)
    words.extend([0xD800_0000 | (0x035 << 18) | 0x1C1F, 1 | (9 << 24)]);
    // 4: v_permlane16_b32 v10, v1, s8, s9 (fi=0, bound_ctrl=0 -> preserve v10 on inactive src)
    words.extend([0xD777_0000 | 10, (256 + 1) | (8 << 9) | (9 << 18)]);
    // 5: v_permlanex16_b32 v11, v1, s8, s9 bound_ctrl:1 (fi=0, bound_ctrl=1 -> 0 on inactive src)
    words.extend([0xD778_0000 | (2 << 11) | 11, (256 + 1) | (8 << 9) | (9 << 18)]);
    // 6: v_permlanex16_b32 v12, v1, s8, s9 fi:1 (fi=1 -> ignore EXEC on src)
    words.extend([0xD778_0000 | (1 << 11) | 12, (256 + 1) | (8 << 9) | (9 << 18)]);

    // Restore full EXEC and store v6..=v12 to consecutive 256-byte slots.
    words.extend(op("s_mov_b64", Some(Arg::S(126)), &[Arg::S(6)]));
    words.extend(op("v_lshlrev_b32", Some(Arg::V(4)), &[Arg::Code(130), Arg::V(0)]));
    words.extend(op("v_add_nc_u32", Some(Arg::V(4)), &[Arg::Lit(OUT as u32), Arg::V(4)]));
    words.extend(op("v_mov_b32", Some(Arg::V(5)), &[Arg::Lit((OUT >> 32) as u32)]));
    for (slot, reg) in (6u32..=12).enumerate() {
        let off = (slot as u32) * 0x100;
        words.extend([0xDC70_8000 | off, 0x007D_0000 | (reg << 8) | 4]);
    }
    words.push(S_ENDPGM);
    let code = words_to_bytes(&words);

    let program = Program::new(&code, true).unwrap();
    let mut start = Wave::new(0);
    start.s[usize::from(EXEC)] = u32::MAX;
    start.s[usize::from(EXEC) + 1] = u32::MAX;
    start.v[0] = std::array::from_fn(|lane| lane as u32);
    let mut host = Sink;
    let mut machine = Machine::new(&program, start, &mut host);
    machine.run().unwrap();
    let want: Vec<Vec<u32>> = (6..=12).map(|r| machine.wave.v[r].to_vec()).collect();

    let cfg = Cfg::build(&code, true, 16).unwrap();
    let lane_regs = super::super::execflow::lane_regs(&cfg, true);
    let rq = super::super::rayquery::Plan::default();
    let names = [
        "ds_bpermute_b32",
        "ds_permute_b32",
        "ds_swizzle_quad",
        "ds_swizzle_bitmode",
        "v_permlane16_preserve",
        "v_permlanex16_zero",
        "v_permlanex16_fi",
    ];
    for guarded in [false, true] {
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            vgprs: 16,
            user_sgpr_count: 4,
            workgroup_size: [64, 1, 1],
            target: Target {
                wave64: Wave64::Paired,
                guarded_lane_shuffle: guarded,
                ..Target::default()
            },
            ..ShaderOptions::default()
        };
        let plan = Wave64Plan::analyze(&cfg, &opts, opts.workgroup_size, false, &lane_regs, &rq);
        assert!(
            !plan.needs_xfer && !plan.coop_barrier,
            "intra-half ds_bpermute/ds_permute must not require cross-warp xfer or coop_barrier (guarded={guarded})"
        );
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        let mut mem = HashMap::new();
        simt::run_workgroup(&compiled.words, 64, &mut mem);
        for (slot, label) in names.iter().enumerate() {
            let base = OUT + (slot as u64) * 0x100;
            let got: Vec<u32> = (0..64u64).map(|lane| mem[&(base + 4 * lane)]).collect();
            assert_eq!(
                got, want[slot],
                "{label} diverged from GFX10.3 interpreter (guarded={guarded})"
            );
        }
    }
}

#[test]
fn wave32_divergent_region_omits_duplicate_ballot_and_promotes_lane_only_phi() {
    // Inside a wave32 divergent `exec region` (forced by a `global_load_dword` in the region),
    // test three masks:
    //  - `s4`: consumed only inside the region -> `LocalOnly` (0 ballots, 0 phi)
    //  - `s5`: consumed as lane-bit AFTER the region -> `RegionPhiOnly` (0 ballots, 1 bool phi)
    //  - `s6`: read as scalar data via `v_mov_b32` AFTER the region -> 1 converged ballot (not 2!)
    const IN_BUF: u64 = 0x1000_0000;
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let mut words = Vec::new();
    words.extend(a("v_mov_b32", Some(Arg::V(8)), &[Arg::Lit(IN_BUF as u32)]));
    words.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((IN_BUF >> 32) as u32)]));
    // Narrow EXEC to lanes 0..16.
    words.extend(a("v_cmpx_gt_u32", None, &[Arg::Code(128 + 16), Arg::V(0)]));
    // Divergent region: global_load_dword v1, v[8:9], off + three v_cmps + in-region v_cndmask.
    words.extend([0xDC30_8000, 0x017D_0008]); // global_load_dword v1, v[8:9], off
    words.extend(a("v_cmp_lt_u32", Some(Arg::S(4)), &[Arg::V(0), Arg::Code(128 + 8)]));
    words.extend(a("v_cndmask_b32", Some(Arg::V(2)), &[Arg::Code(129), Arg::Code(130), Arg::S(4)]));
    words.extend(a("v_cmp_ge_u32", Some(Arg::S(5)), &[Arg::V(0), Arg::Code(128 + 6)]));
    words.extend(a("v_cmp_lt_u32", Some(Arg::S(6)), &[Arg::V(0), Arg::Code(128 + 10)]));
    // Restore EXEC = -1 (breaks region -> merge_lbl).
    words.extend(a("s_mov_b32", Some(Arg::S(126)), &[Arg::Code(193)]));
    // Post-region lane-only read of s5 (inactive lanes 16..31 must observe false!).
    words.extend(a("v_cndmask_b32", Some(Arg::V(3)), &[Arg::Code(128 + 10), Arg::Code(128 + 30), Arg::S(5)]));
    // Post-region scalar read of s6 (must observe 0x0000_03FF across all lanes!).
    words.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::S(6)]));
    // Store v2, v3, v4 at OUT + lane * 16.
    words.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(132), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    words.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
    words.extend([0xDC70_8000, 0x007D_0206]); // offset 0: v2
    words.extend([0xDC70_8004, 0x007D_0306]); // offset 4: v3
    words.extend([0xDC70_8008, 0x007D_0406]); // offset 8: v4
    words.push(S_ENDPGM);

    let code = words_to_bytes(&words);
    let base_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        vgprs: 10,
        target: Target {
            nvidia_shapes: false,
            ..Target::default()
        },
        ..ShaderOptions::default()
    };
    let nv_opts = ShaderOptions {
        target: Target {
            nvidia_shapes: true,
            ..base_opts.target
        },
        ..base_opts.clone()
    };
    let base = translate_gfx10_to_spirv(&code, &base_opts).unwrap();
    let nv = translate_gfx10_to_spirv(&code, &nv_opts).unwrap();
    assert_spirv_valid(&nv.as_bytes());
    // Base emits 2 ballots per v_cmp (1 in-region + 1 at merge = 6 ballots for s4/s5/s6).
    // With nvidia_shapes, s4 & s5 emit 0 ballots and s6 emits 1 converged ballot (-5 ballots!).
    assert_eq!(
        count_op(&nv.words, ops::OP_GROUP_NON_UNIFORM_BALLOT) + 5,
        count_op(&base.words, ops::OP_GROUP_NON_UNIFORM_BALLOT),
        "wave32 in_region + RegionPhiOnly + LocalOnly must eliminate 5 of 6 ballots"
    );

    let mut mem = HashMap::new();
    mem.insert(IN_BUF, 0x1234_5678);
    simt::run_workgroup(&nv.words, 32, &mut mem);
    let want = interpret_wave_v(&code, false, 32, &[(IN_BUF, 0x1234_5678)], &[2, 3, 4]);
    for lane in 0..32usize {
        let base_addr = OUT + (lane as u64) * 16;
        assert_eq!(mem[&base_addr], want[0][lane], "lane {lane} v2");
        assert_eq!(mem[&(base_addr + 4)], want[1][lane], "lane {lane} v3 (RegionPhiOnly)");
        assert_eq!(mem[&(base_addr + 8)], want[2][lane], "lane {lane} v4 (scalar s6)");
    }
}

#[test]
fn salu_bool_preserves_live_scc_and_non_mask_scalar_reads() {
    // Case A: `s_and_b32 s6, s4, s5` whose SCC is consumed by `s_cselect_b32` must NOT be elided,
    // yet `v_cndmask_b32` still reads `s6` from `lane_bool_cache` with exact results.
    // Case B: `v_cndmask_b32 v2, vcc_lo, 55, vcc_lo` reads `vcc_lo` as scalar data (`src0`) AND
    // as a lane mask (`src2`) -> `vcc_lo` MUST stay `LiveScalar` (not elided!).
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let mut words = Vec::new();
    words.extend(a("v_cmp_ge_u32", Some(Arg::S(4)), &[Arg::V(0), Arg::Code(128 + 10)]));
    words.extend(a("v_cmp_lt_u32", Some(Arg::S(5)), &[Arg::V(0), Arg::Code(128 + 20)]));
    words.extend(a("s_and_b32", Some(Arg::S(6)), &[Arg::S(4), Arg::S(5)]));
    // Live SCC consumer!
    words.extend(a("s_cselect_b32", Some(Arg::S(7)), &[Arg::Code(128 + 60), Arg::Code(128 + 33)]));
    words.extend(a("v_cndmask_b32", Some(Arg::V(1)), &[Arg::Code(129), Arg::Code(130), Arg::S(6)]));
    // Case B: vcc_lo = (lane < 5) -> 0x1F; used in BOTH src0 and src2 of v_cndmask_b32.
    words.extend(a("v_cmp_lt_u32", Some(Arg::S(106)), &[Arg::V(0), Arg::Code(128 + 5)]));
    words.extend(a("v_cndmask_b32", Some(Arg::V(2)), &[Arg::S(106), Arg::Code(128 + 55), Arg::S(106)]));
    words.extend(a("v_mov_b32", Some(Arg::V(3)), &[Arg::S(7)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(8)), &[Arg::Code(132), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32), Arg::V(8)]));
    words.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((OUT >> 32) as u32)]));
    words.extend([0xDC70_8000, 0x007D_0108]); // offset 0: v1
    words.extend([0xDC70_8004, 0x007D_0208]); // offset 4: v2
    words.extend([0xDC70_8008, 0x007D_0308]); // offset 8: v3 (s7 from s_cselect)
    words.push(S_ENDPGM);

    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        vgprs: 10,
        target: Target {
            nvidia_shapes: true,
            ..Target::default()
        },
        ..ShaderOptions::default()
    };
    let code = words_to_bytes(&words);
    let want = interpret_wave_v(&code, false, 32, &[], &[1, 2, 3]);
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let mut mem = HashMap::new();
    simt::run_workgroup(&compiled.words, 32, &mut mem);
    for lane in 0..32usize {
        let base = OUT + (lane as u64) * 16;
        assert_eq!(mem[&base], want[0][lane], "lane {lane} v1");
        assert_eq!(mem[&(base + 4)], want[1][lane], "lane {lane} v2");
        assert_eq!(mem[&(base + 8)], want[2][lane], "lane {lane} s_cselect");
    }
}

#[test]
fn paired_wave64_lane_bool_elides_w64_ballots_across_dead_block_exit() {
    // Paired wave64 `[128, 1, 1]`: two `v_cmp_*` + `s_andn2_b64` + `v_cndmask_b32` followed by
    // an unconditional branch to an exit block where those SGPRs are dead. Inter-block SGPR
    // liveness + SALU boolean elision must eliminate the `w64_ballot` barriers while preserving
    // exact results across all 128 lanes (both 32-lane halves of both wave64s).
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let mut words = Vec::new();
    words.extend(a("v_mov_b32", Some(Arg::V(5)), &[Arg::Lit(80)]));
    words.extend(a("v_cmpx_gt_u32", None, &[Arg::Lit(100), Arg::V(0)]));
    words.extend(a("v_cmp_ge_u32", Some(Arg::S(4)), &[Arg::V(0), Arg::Code(128 + 20)]));
    words.extend(a("v_cmp_lt_u32", Some(Arg::S(6)), &[Arg::V(0), Arg::V(5)]));
    words.extend(a("s_and_b64", Some(Arg::S(8)), &[Arg::S(4), Arg::S(6)]));
    words.extend(a("s_andn2_b64", Some(Arg::S(10)), &[Arg::S(126), Arg::S(8)]));
    words.extend(a("v_cndmask_b32", Some(Arg::V(1)), &[Arg::Code(128 + 5), Arg::Code(128 + 9), Arg::S(10)]));
    words.push(0xBF82_0000); // s_branch +0 (splits into a second CFG basic block!)
    words.extend(a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(8)), &[Arg::Code(130), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32), Arg::V(8)]));
    words.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((OUT >> 32) as u32)]));
    words.extend([0xDC70_8000, 0x007D_0108]);
    words.push(S_ENDPGM);

    let code = words_to_bytes(&words);
    let mut base_target = paired_target();
    base_target.nvidia_shapes = false;
    let base_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        workgroup_size: [128, 1, 1],
        vgprs: 10,
        target: base_target,
        ..ShaderOptions::default()
    };
    let nv_opts = ShaderOptions {
        target: Target {
            nvidia_shapes: true,
            ..base_target
        },
        ..base_opts.clone()
    };
    let base = translate_gfx10_to_spirv(&code, &base_opts).unwrap();
    let nv = translate_gfx10_to_spirv(&code, &nv_opts).unwrap();
    assert_spirv_valid(&nv.as_bytes());
    assert!(
        count_op(&nv.words, ops::OP_GROUP_NON_UNIFORM_BALLOT) + 2
            <= count_op(&base.words, ops::OP_GROUP_NON_UNIFORM_BALLOT),
        "paired wave64 inter-block liveness + SALU bool elision must drop both v_cmp ballots"
    );

    let want = interpret_wave_v(&code, true, 128, &[], &[1]);
    let mut mem = HashMap::new();
    simt::run_workgroup(&nv.words, 128, &mut mem);
    let got: Vec<u32> = (0..128u64).map(|lane| mem[&(OUT + lane * 4)]).collect();
    assert_eq!(got, want[0], "paired wave64 lane-bool diverged from GFX10 interpreter");
}

#[test]
fn guarded_lane_shuffle_caches_active_subgroup_mask_per_block() {
    // Two consecutive `v_readlane_b32` ops in the same basic block with `guarded_lane_shuffle`
    // and `nvidia_shapes` must share one `OpGroupNonUniformBallot(true)` mask.
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let mut words = Vec::new();
    words.extend(a("v_add_nc_u32", Some(Arg::V(2)), &[Arg::V(0), Arg::Lit(10)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(3)), &[Arg::V(0), Arg::Lit(20)]));
    // VOP3 v_readlane_b32 s4, v2, 5 (op=0x360, sdst=4, src0=v2(258), src1=133(5))
    words.extend([0xD500_0000 | (0x360 << 16) | 4, (133 << 9) | 258]);
    // VOP3 v_readlane_b32 s5, v3, 7 (op=0x360, sdst=5, src0=v3(259), src1=135(7))
    words.extend([0xD500_0000 | (0x360 << 16) | 5, (135 << 9) | 259]);
    words.extend(a("s_add_u32", Some(Arg::S(4)), &[Arg::S(4), Arg::S(5)]));
    words.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::S(4)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(8)), &[Arg::Code(130), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32), Arg::V(8)]));
    words.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((OUT >> 32) as u32)]));
    words.extend([0xDC70_8000, 0x007D_0408]);
    words.push(S_ENDPGM);

    let code = words_to_bytes(&words);
    let base_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        vgprs: 10,
        target: Target {
            guarded_lane_shuffle: true,
            nvidia_shapes: false,
            ..Target::default()
        },
        ..ShaderOptions::default()
    };
    let nv_opts = ShaderOptions {
        target: Target {
            nvidia_shapes: true,
            ..base_opts.target
        },
        ..base_opts.clone()
    };
    let base = translate_gfx10_to_spirv(&code, &base_opts).unwrap();
    let nv = translate_gfx10_to_spirv(&code, &nv_opts).unwrap();
    assert_spirv_valid(&nv.as_bytes());
    assert_eq!(
        count_op(&nv.words, ops::OP_GROUP_NON_UNIFORM_BALLOT) + 1,
        count_op(&base.words, ops::OP_GROUP_NON_UNIFORM_BALLOT),
        "two v_readlane_b32 shuffles in one block must share one active-subgroup ballot"
    );
    let want = interpret_wave_v(&code, false, 32, &[], &[4]);
    let mut mem = HashMap::new();
    simt::run_workgroup(&nv.words, 32, &mut mem);
    let got: Vec<u32> = (0..32u64).map(|lane| mem[&(OUT + lane * 4)]).collect();
    assert_eq!(got, want[0], "cached active-subgroup shuffle diverged from GFX10 interpreter");
}

#[test]
fn divergent_region_scalar_read_and_v_div_fmas_match_interpreter() {
    // Regression for:
    // 1. In-region scalar reads (`v_mov_b32 v4, s6` and `v_mbcnt_lo_u32_b32 v5, s6, 0`) in wave32
    //    and native wave64 must split the region instead of observing a `0` placeholder.
    // 2. Implicit `VCC` read by `v_div_fmas_f32` after a divergent region must keep `VCC` live
    //    instead of dropping its merge ballot as `LocalOnly`.
    const IN_BUF: u64 = 0x1000_0000;
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };

    // Case 1: in-region scalar read before EXEC restore.
    let mut words = Vec::new();
    words.extend(a("v_mov_b32", Some(Arg::V(8)), &[Arg::Lit(IN_BUF as u32)]));
    words.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((IN_BUF >> 32) as u32)]));
    words.extend(a("v_cmpx_gt_u32", None, &[Arg::Code(128 + 16), Arg::V(0)]));
    words.extend([0xDC30_8000, 0x017D_0008]); // global_load_dword v1, v[8:9], off
    words.extend(a("v_cmp_lt_u32", Some(Arg::S(6)), &[Arg::V(0), Arg::Code(128 + 10)]));
    words.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::S(6)]));
    // VOP3 v_mbcnt_lo_u32_b32 v5, s6, 0 (op=0x365, vd=5, src0=s6(6), src1=128(0))
    words.extend([0xD400_0000 | (0x365 << 16) | 5, 6 | (128 << 9)]);
    words.extend(a("s_mov_b32", Some(Arg::S(126)), &[Arg::Code(193)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(131), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    words.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
    words.extend([0xDC70_8000, 0x007D_0406]);
    words.extend([0xDC70_8004, 0x007D_0506]);
    words.push(S_ENDPGM);
    let code = words_to_bytes(&words);
    let want = interpret_wave_v(&code, false, 32, &[(IN_BUF, 0x1234_5678)], &[4, 5]);
    let nv32 = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            vgprs: 10,
            target: Target {
                nvidia_shapes: true,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&nv32.as_bytes());
    let mut mem = HashMap::new();
    mem.insert(IN_BUF, 0x1234_5678);
    simt::run_workgroup(&nv32.words, 32, &mut mem);
    for lane in 0..32usize {
        assert_eq!(mem[&(OUT + (lane as u64) * 8)], want[0][lane], "lane {lane} v4");
        assert_eq!(mem[&(OUT + (lane as u64) * 8 + 4)], want[1][lane], "lane {lane} v5");
    }
    // Native wave64 must also split before `v_mov_b32 v4, s6` when `defer_region_ballots` is set.
    let cfg64 = Cfg::build(&code, true, 10).unwrap();
    let plan = super::super::execflow::plan_region(&cfg64.blocks[0].insts, 3, true, false, false, false, true)
        .unwrap();
    assert!(
        plan.region.len() == 2,
        "native wave64 plan_region must stop before in-region scalar read v_mov_b32 v4, s6 (got {:?})",
        plan.region
    );
    let nv64 = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [64, 1, 1],
            vgprs: 10,
            target: Target {
                wave64: Wave64::Native,
                nvidia_shapes: true,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&nv64.as_bytes());

    // Case 2: implicit VCC read by `v_div_fmas_f32` after a divergent region (wave32 + paired wave64).
    for (wave64, threads, target) in [
        (false, 32usize, Target { nvidia_shapes: true, ..Target::default() }),
        (true, 64usize, Target { nvidia_shapes: true, ..paired_target() }),
    ] {
        let mut w = Vec::new();
        w.extend(a("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit(1.5_f32.to_bits())]));
        w.extend(a("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(2.0_f32.to_bits())]));
        w.extend(a("v_mov_b32", Some(Arg::V(8)), &[Arg::Lit(IN_BUF as u32)]));
        w.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((IN_BUF >> 32) as u32)]));
        w.extend(a("v_cmpx_gt_u32", None, &[Arg::Code(128 + 16), Arg::V(0)]));
        w.extend([0xDC30_8000, 0x017D_0008]); // global_load_dword v1 -> forces divergent region
        w.extend(a("v_cmp_lt_u32", Some(Arg::S(106)), &[Arg::V(0), Arg::Code(128 + 10)]));
        let exec_restore = if wave64 { "s_mov_b64" } else { "s_mov_b32" };
        w.extend(a(exec_restore, Some(Arg::S(126)), &[Arg::Code(193)]));
        // VOP3 v_div_fmas_f32 v3, v2, v2, v2 (op=0x16F, vd=3, src0=v2(258), src1=v2(258), src2=v2(258))
        w.extend([0xD56F_0003, (258 << 18) | (258 << 9) | 258]);
        w.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(130), Arg::V(0)]));
        w.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
        w.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
        w.extend([0xDC70_8000, 0x007D_0306]);
        w.push(S_ENDPGM);
        let bytes = words_to_bytes(&w);
        let base_target = Target {
            nvidia_shapes: false,
            ..target
        };
        let base = translate_gfx10_to_spirv(
            &bytes,
            &ShaderOptions {
                stage: ShaderStage::Compute,
                wave64,
                workgroup_size: [threads as u32, 1, 1],
                vgprs: 10,
                target: base_target,
                ..ShaderOptions::default()
            },
        )
        .unwrap();
        let compiled = translate_gfx10_to_spirv(
            &bytes,
            &ShaderOptions {
                stage: ShaderStage::Compute,
                wave64,
                workgroup_size: [threads as u32, 1, 1],
                vgprs: 10,
                target,
                ..ShaderOptions::default()
            },
        )
        .unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        let mut base_mem = HashMap::new();
        base_mem.insert(IN_BUF, 1.0_f32.to_bits());
        simt::run_workgroup(&base.words, threads, &mut base_mem);
        let mut mem = HashMap::new();
        mem.insert(IN_BUF, 1.0_f32.to_bits());
        simt::run_workgroup(&compiled.words, threads, &mut mem);
        let scaled = (6.0_f32 * 2.0_f32.powi(32)).to_bits();
        let plain = 6.0_f32.to_bits();
        for l in 0..threads as u64 {
            let got = mem[&(OUT + l * 4)];
            assert_eq!(got, base_mem[&(OUT + l * 4)], "v_div_fmas_f32 diverged from base (wave64={wave64}, lane={l})");
            assert_eq!(got, if l < 10 { scaled } else { plain }, "v_div_fmas_f32 wrong VCC scaling (wave64={wave64}, lane={l})");
        }
    }
}

#[test]
fn elided_v_cmp_under_narrowed_exec_masks_inactive_lanes_after_exec_widens() {
    // Regression pinning `eff_for_cache` in `write_lane_mask`: when an elided `v_cmp` executes
    // under narrowed EXEC (outside a divergent region), inactive lanes must read 0 from the
    // cached lane-bool even after EXEC widens before `v_cndmask_b32`.
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let mut words = Vec::new();
    words.extend(a("v_cmpx_gt_u32", None, &[Arg::Code(128 + 20), Arg::V(0)])); // lanes 0..19 active
    words.extend(a("v_cmp_ge_u32", Some(Arg::S(4)), &[Arg::V(0), Arg::Code(128 + 4)])); // true on 4..31, masked to 4..19
    words.extend(a("s_mov_b32", Some(Arg::S(126)), &[Arg::Code(193)])); // exec_lo = -1
    words.extend(a("v_cndmask_b32", Some(Arg::V(1)), &[Arg::Code(128), Arg::Code(129), Arg::S(4)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(130), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    words.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
    words.extend([0xDC70_8000, 0x007D_0106]); // global_store_dword v[6:7], v1
    words.push(S_ENDPGM);
    let code = words_to_bytes(&words);
    let want = interpret_wave_v(&code, false, 32, &[], &[1]);
    let base = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            vgprs: 8,
            target: Target {
                nvidia_shapes: false,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    let compiled = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            vgprs: 8,
            target: Target {
                nvidia_shapes: true,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    assert!(
        count_op(&compiled.words, ops::OP_GROUP_NON_UNIFORM_BALLOT)
            < count_op(&base.words, ops::OP_GROUP_NON_UNIFORM_BALLOT),
        "v_cmp_ge_u32 s4 must be elided via lane_bool_cache (compiled={}, base={})",
        count_op(&compiled.words, ops::OP_GROUP_NON_UNIFORM_BALLOT),
        count_op(&base.words, ops::OP_GROUP_NON_UNIFORM_BALLOT),
    );
    let mut mem = HashMap::new();
    simt::run_workgroup(&compiled.words, 32, &mut mem);
    for lane in 0..32usize {
        let got = mem[&(OUT + (lane as u64) * 4)];
        let expected = u32::from((4..20).contains(&lane));
        assert_eq!(got, want[0][lane], "lane {lane} diverged from interpreter");
        assert_eq!(got, expected, "lane {lane} expected {expected}");
    }
}

#[test]
fn wrexec_sets_modifies_exec_and_preserves_exec_read_mask() {
    // Regression: `_wrexec_` implicitly writes EXEC; `cfg.modifies_exec` must see it so
    // `s_mov_b32 s4, exec_lo` does not elide to constant `true` in shaders with no other EXEC writers.
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let mut words = Vec::new();
    words.extend(a("s_andn2_wrexec_b32", Some(Arg::S(8)), &[Arg::Code(193)])); // EXEC = (-1) & ~(-1) = 0
    words.extend(a("s_mov_b32", Some(Arg::S(4)), &[Arg::S(126)])); // s4 = exec_lo (0)
    words.extend(a("s_andn2_wrexec_b32", Some(Arg::S(9)), &[Arg::Code(193)])); // EXEC = (-1) & ~0 = -1
    words.extend(a("v_cndmask_b32", Some(Arg::V(1)), &[Arg::Code(128), Arg::Code(129), Arg::S(4)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(130), Arg::V(0)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    words.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
    words.extend([0xDC70_8000, 0x007D_0106]); // global_store_dword v[6:7], v1
    words.push(S_ENDPGM);
    let code = words_to_bytes(&words);
    let want = interpret_wave_v(&code, false, 32, &[], &[1]);
    let compiled = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            vgprs: 8,
            target: Target {
                nvidia_shapes: true,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let mut mem = HashMap::new();
    simt::run_workgroup(&compiled.words, 32, &mut mem);
    for lane in 0..32usize {
        let got = mem[&(OUT + (lane as u64) * 4)];
        assert_eq!(got, want[0][lane], "lane {lane} diverged from interpreter");
        assert_eq!(got, 0, "lane {lane} must read exec_lo == 0 after s_andn2_wrexec_b32");
    }
    let cfg = Cfg::build(&code, false, 8).unwrap();
    assert!(cfg.modifies_exec, "_wrexec_ must mark cfg.modifies_exec");
}

#[test]
fn wave64_region_merge_cache_and_partial_half_writes_match_interpreter() {
    // Regression for:
    // 3. Wave64 region merges must not evict their own `lane_bool_cache` entry when writing the
    //    high half (`c + 1`), and in-place `cache_salu` chains must preserve upstream cache demand.
    // 4. Wave64 32-bit half-writes (`s_mov_b32 s4, 0`, `s_mov_b32 s7, 0`, overlapping `v_cmp s[9:10]`,
    //    and half-write after an SALU pair) must keep scalar storage live for the surviving half.
    const IN_BUF: u64 = 0x1000_0000;
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };

    // Case A (Bug 3 + in-place cache_salu): divergent region defines s[4:5] (scalar-live) and
    // s[6:7] (RegionPhiOnly), followed by elided `s_and_b64 s[8:9], s[4:5], s[6:7]` and an
    // in-place `cache_salu` chain on `s[10:11]`.
    let mut w = Vec::new();
    w.extend(a("v_mov_b32", Some(Arg::V(8)), &[Arg::Lit(IN_BUF as u32)]));
    w.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((IN_BUF >> 32) as u32)]));
    w.extend(a("v_cmpx_gt_u32", None, &[Arg::Code(128 + 48), Arg::V(0)]));
    w.extend([0xDC30_8000, 0x017D_0008]); // global_load_dword v1 -> forces divergent region
    w.extend(a("v_cmp_ge_u32", Some(Arg::S(4)), &[Arg::V(0), Arg::Code(128 + 12)]));
    w.extend(a("v_cmp_lt_u32", Some(Arg::S(6)), &[Arg::V(0), Arg::Code(128 + 40)]));
    w.extend(a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]));
    w.extend(a("s_and_b64", Some(Arg::S(8)), &[Arg::S(4), Arg::S(6)]));
    // In-place SALU chain (`s[10:11]`) consumed only via elided lane-bool ops so `s[6:7]` stays
    // `RegionPhiOnly` and `s[10:11]` exercises pure in-place `cache_salu` demand propagation.
    w.extend(a("s_or_b64", Some(Arg::S(10)), &[Arg::S(4), Arg::S(6)]));
    w.extend(a("s_and_b64", Some(Arg::S(10)), &[Arg::S(10), Arg::S(8)]));
    w.extend(a("s_xor_b64", Some(Arg::S(12)), &[Arg::S(10), Arg::S(4)]));
    w.extend(a("v_cndmask_b32", Some(Arg::V(2)), &[Arg::Code(128 + 10), Arg::Code(128 + 20), Arg::S(8)]));
    w.extend(a("v_cndmask_b32", Some(Arg::V(3)), &[Arg::Code(128 + 30), Arg::Code(128 + 40), Arg::S(12)]));
    w.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::S(4)]));
    w.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(132), Arg::V(0)]));
    w.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    w.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
    w.extend([0xDC70_8000, 0x007D_0206]);
    w.extend([0xDC70_8004, 0x007D_0306]);
    w.extend([0xDC70_8008, 0x007D_0406]);
    w.push(S_ENDPGM);
    let bytes_a = words_to_bytes(&w);
    let want_a = interpret_wave_v(&bytes_a, true, 64, &[(IN_BUF, 0x55)], &[2, 3, 4]);
    let paired_a = translate_gfx10_to_spirv(
        &bytes_a,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [64, 1, 1],
            vgprs: 10,
            target: Target {
                nvidia_shapes: true,
                ..paired_target()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&paired_a.as_bytes());
    let mut mem = HashMap::new();
    mem.insert(IN_BUF, 0x55);
    simt::run_workgroup(&paired_a.words, 64, &mut mem);
    for (slot, want_slot) in want_a.iter().enumerate() {
        for (lane, &want) in want_slot.iter().enumerate().take(64) {
            let base = OUT + (lane as u64) * 16;
            assert_eq!(
                mem[&(base + (slot as u64) * 4)],
                want,
                "Bug 3 case A slot {slot} lane {lane}"
            );
        }
    }
    let native_a = translate_gfx10_to_spirv(
        &bytes_a,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [64, 1, 1],
            vgprs: 10,
            target: Target {
                wave64: Wave64::Native,
                nvidia_shapes: true,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&native_a.as_bytes());

    // Case B (Bug 4): 32-bit partial half-writes & overlapping pair writes in wave64.
    let mut wb = Vec::new();
    // 1. Low half overwritten (`s4 = 0`), high half (`s5`) must survive for lanes 32..63.
    wb.extend(a("v_cmp_ge_u32", Some(Arg::S(4)), &[Arg::V(0), Arg::Code(128 + 32)]));
    wb.extend(a("s_mov_b32", Some(Arg::S(4)), &[Arg::Code(128)]));
    wb.extend(a("v_cndmask_b32", Some(Arg::V(1)), &[Arg::Code(128), Arg::Code(129), Arg::S(4)]));
    // 2. High half overwritten (`s7 = 0`), low half (`s6`) must survive for lanes 0..31.
    wb.extend(a("v_cmp_lt_u32", Some(Arg::S(6)), &[Arg::V(0), Arg::Code(128 + 48)]));
    wb.extend(a("s_mov_b32", Some(Arg::S(7)), &[Arg::Code(128)]));
    wb.extend(a("v_cndmask_b32", Some(Arg::V(2)), &[Arg::Code(128), Arg::Code(129), Arg::S(6)]));
    // 3. VCC half-write (`s_mov_b32 vcc_lo, 0`), `v_cndmask` must keep `vcc_hi` (`s107`) live.
    wb.extend(a("v_cmp_ge_u32", Some(Arg::S(106)), &[Arg::V(0), Arg::Code(128 + 16)]));
    wb.extend(a("s_mov_b32", Some(Arg::S(106)), &[Arg::Code(128)]));
    wb.extend(a("v_cndmask_b32", Some(Arg::V(3)), &[Arg::Code(128), Arg::Code(129), Arg::S(106)]));
    // 4. Elided SALU pair followed by low-half write (`s16 = 0`) -> SALU pair must materialize!
    wb.extend(a("v_cmp_ge_u32", Some(Arg::S(12)), &[Arg::V(0), Arg::Code(128 + 8)]));
    wb.extend(a("v_cmp_lt_u32", Some(Arg::S(14)), &[Arg::V(0), Arg::Code(128 + 56)]));
    wb.extend(a("s_and_b64", Some(Arg::S(16)), &[Arg::S(12), Arg::S(14)]));
    wb.extend(a("s_mov_b32", Some(Arg::S(16)), &[Arg::Code(128)]));
    wb.extend(a("v_cndmask_b32", Some(Arg::V(4)), &[Arg::Code(128), Arg::Code(129), Arg::S(16)]));
    wb.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(132), Arg::V(0)]));
    wb.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    wb.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
    wb.extend([0xDC70_8000, 0x007D_0106]);
    wb.extend([0xDC70_8004, 0x007D_0206]);
    wb.extend([0xDC70_8008, 0x007D_0306]);
    wb.extend([0xDC70_800C, 0x007D_0406]);
    wb.push(S_ENDPGM);
    let bytes_b = words_to_bytes(&wb);
    let want_b = interpret_wave_v(&bytes_b, true, 64, &[], &[1, 2, 3, 4]);
    let paired_b = translate_gfx10_to_spirv(
        &bytes_b,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [64, 1, 1],
            vgprs: 10,
            target: Target {
                nvidia_shapes: true,
                ..paired_target()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&paired_b.as_bytes());
    let mut mem_b = HashMap::new();
    simt::run_workgroup(&paired_b.words, 64, &mut mem_b);
    for (slot, want_slot) in want_b.iter().enumerate() {
        for (lane, &want) in want_slot.iter().enumerate().take(64) {
            let base = OUT + (lane as u64) * 16;
            assert_eq!(
                mem_b[&(base + (slot as u64) * 4)],
                want,
                "Bug 4 case B slot {slot} lane {lane}"
            );
        }
    }
}

#[test]
fn paired_barrier_slice_vccz_data_loop_and_dispatch_threads_match_interpreter() {
    // Regression for:
    // 5. Paired compute `lower_block_inst_slice` around `s_barrier` must not drop masks or `SCC`
    //    needed in the post-barrier suffix of the same basic block.
    // 6. `src_vccz` (`Const(251)`) data operand on `v_cndmask_b32` alongside `vcc_lo` mask read
    //    must keep `VCC` materialized (both straight-line and in a divergent region).
    // 7. Loop-carried lane-mask + `SCC` across a backedge, and `dispatch_threads: true` not
    //    substituting `const_bool(true)` for `exec_lo` when `!modifies_exec`.
    const IN_BUF: u64 = 0x1000_0000;
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };

    // Case A (Bug 5): paired compute [128, 1, 1] with masked branch containing pre-barrier
    // `v_cmp` + `s_and_b64` (setting SCC) -> `s_barrier` -> post-barrier reads of both.
    let mut w5 = Vec::new();
    w5.extend(a("s_mov_b32", Some(Arg::S(4)), &[Arg::Code(129)])); // uniform non-zero
    w5.extend(a("s_cmp_eq_u32", None, &[Arg::S(4), Arg::Code(128)]));
    w5.push(0xBF85_0000); // s_cbranch_scc1 -> patched to skip barrier block
    let skip_idx = w5.len() - 1;
    let body_start = w5.len();
    w5.extend(a("v_cmp_lt_u32", Some(Arg::S(10)), &[Arg::V(0), Arg::Code(128 + 8)]));
    w5.extend(a("s_and_b64", Some(Arg::S(12)), &[Arg::S(10), Arg::S(10)])); // sets SCC = (s10 != 0)
    w5.push(0xBF8A_0000); // s_barrier (splits block via lower_block_inst_slice!)
    w5.extend(a("s_cselect_b32", Some(Arg::S(14)), &[Arg::Code(128 + 55), Arg::Code(128 + 11)]));
    w5.extend(a("v_mov_b32", Some(Arg::V(3)), &[Arg::S(10)]));
    w5.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::S(14)]));
    let after_body = w5.len();
    w5[skip_idx] = 0xBF85_0000 | ((after_body - body_start) as u32 & 0xFFFF);
    w5.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(131), Arg::V(0)]));
    w5.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    w5.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
    w5.extend([0xDC70_8000, 0x007D_0306]);
    w5.extend([0xDC70_8004, 0x007D_0406]);
    w5.push(S_ENDPGM);
    let bytes5 = words_to_bytes(&w5);
    let want5 = interpret_wave_v(&bytes5, true, 128, &[], &[3, 4]);
    let paired5 = translate_gfx10_to_spirv(
        &bytes5,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [128, 1, 1],
            vgprs: 10,
            target: Target {
                nvidia_shapes: true,
                ..paired_target()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&paired5.as_bytes());
    let mut mem5 = HashMap::new();
    simt::run_workgroup(&paired5.words, 128, &mut mem5);
    for lane in 0..128usize {
        assert_eq!(mem5[&(OUT + (lane as u64) * 8)], want5[0][lane], "Bug 5 v3 lane {lane}");
        assert_eq!(mem5[&(OUT + (lane as u64) * 8 + 4)], want5[1][lane], "Bug 5 v4 (SCC) lane {lane}");
    }

    // Case B (Bug 6): `v_cndmask_b32 v2, src_vccz, v3, vcc` both straight-line and in a region.
    let mut w6 = Vec::new();
    w6.extend(a("v_mov_b32", Some(Arg::V(3)), &[Arg::Code(128 + 42)]));
    w6.extend(a("v_mov_b32", Some(Arg::V(8)), &[Arg::Lit(IN_BUF as u32)]));
    w6.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Lit((IN_BUF >> 32) as u32)]));
    // Straight-line: vcc = (lane < 0) -> 0 -> src_vccz = 1; v_cndmask picks src0 = src_vccz = 1!
    w6.extend(a("v_cmp_lt_u32", Some(Arg::S(106)), &[Arg::V(0), Arg::Code(128)]));
    w6.extend([0xD501_0002, (106 << 18) | (259 << 9) | 251]); // v_cndmask_b32 v2, src_vccz, v3, vcc
    // Divergent region: vcc = (lane < 10) -> non-zero -> src_vccz = 0; v_cndmask picks 0 or 42!
    w6.extend(a("v_cmpx_gt_u32", None, &[Arg::Code(128 + 16), Arg::V(0)]));
    w6.extend([0xDC30_8000, 0x017D_0008]); // global_load_dword v1
    w6.extend(a("v_cmp_lt_u32", Some(Arg::S(106)), &[Arg::V(0), Arg::Code(128 + 10)]));
    w6.extend([0xD501_0004, (106 << 18) | (259 << 9) | 251]); // v_cndmask_b32 v4, src_vccz, v3, vcc
    w6.extend(a("s_mov_b32", Some(Arg::S(126)), &[Arg::Code(193)]));
    w6.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(131), Arg::V(0)]));
    w6.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    w6.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
    w6.extend([0xDC70_8000, 0x007D_0206]);
    w6.extend([0xDC70_8004, 0x007D_0406]);
    w6.push(S_ENDPGM);
    let bytes6 = words_to_bytes(&w6);
    let want6 = interpret_wave_v(&bytes6, false, 32, &[(IN_BUF, 7)], &[2, 4]);
    let nv6 = translate_gfx10_to_spirv(
        &bytes6,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            vgprs: 10,
            target: Target {
                nvidia_shapes: true,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&nv6.as_bytes());
    let mut mem6 = HashMap::new();
    mem6.insert(IN_BUF, 7);
    simt::run_workgroup(&nv6.words, 32, &mut mem6);
    for lane in 0..32usize {
        assert_eq!(mem6[&(OUT + (lane as u64) * 8)], want6[0][lane], "Bug 6 straight-line lane {lane}");
        assert_eq!(mem6[&(OUT + (lane as u64) * 8 + 4)], want6[1][lane], "Bug 6 in-region lane {lane}");
    }

    // Case C: loop carrying lane-mask `s4` and `SCC` across the backedge into the loop header.
    let mut wl = Vec::new();
    wl.extend(a("s_mov_b32", Some(Arg::S(5)), &[Arg::Code(128)]));
    wl.extend(a("v_mov_b32", Some(Arg::V(1)), &[Arg::Code(128)]));
    wl.extend(a("v_cmp_lt_u32", Some(Arg::S(4)), &[Arg::V(0), Arg::Code(128 + 12)]));
    wl.extend(a("s_cmp_eq_u32", None, &[Arg::Code(128), Arg::Code(129)])); // initial SCC = 0
    let loop_hdr = wl.len();
    wl.extend(a("s_cselect_b32", Some(Arg::S(7)), &[Arg::Code(128 + 10), Arg::Code(128 + 1)])); // reads SCC carried into header
    wl.extend(a("v_cndmask_b32", Some(Arg::V(2)), &[Arg::Code(129), Arg::Code(130), Arg::S(4)]));
    wl.extend(a("v_add_nc_u32", Some(Arg::V(1)), &[Arg::V(1), Arg::V(2)]));
    wl.extend(a("v_add_nc_u32", Some(Arg::V(1)), &[Arg::S(7), Arg::V(1)]));
    wl.extend(a("s_add_u32", Some(Arg::S(5)), &[Arg::S(5), Arg::Code(129)]));
    wl.extend(a("s_cmp_lt_u32", None, &[Arg::S(5), Arg::Code(128 + 3)]));
    let rel = (loop_hdr as i32) - ((wl.len() + 1) as i32);
    wl.push(0xBF85_0000 | (rel as i16 as u16 as u32)); // s_cbranch_scc1 loop_hdr (carries SCC = 1 to header)
    wl.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(130), Arg::V(0)]));
    wl.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    wl.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
    wl.extend([0xDC70_8000, 0x007D_0106]);
    wl.push(S_ENDPGM);
    let bytes_l = words_to_bytes(&wl);
    let want_l = interpret_wave_v(&bytes_l, false, 32, &[], &[1]);
    let nv_l = translate_gfx10_to_spirv(
        &bytes_l,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            vgprs: 10,
            target: Target {
                nvidia_shapes: true,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&nv_l.as_bytes());
    let mut mem_l = HashMap::new();
    simt::run_workgroup(&nv_l.words, 32, &mut mem_l);
    let got_l: Vec<u32> = (0..32u64).map(|l| mem_l[&(OUT + l * 4)]).collect();
    assert_eq!(got_l, want_l[0], "loop-carried lane mask diverged from GFX10 interpreter");

    // Case D: `dispatch_threads: true` (Compute sets `modifies_exec = true`, so `exec_active()`
    // reads the real `EXEC` bit and legitimately elides the `v_cmp` + `s_and_b32` ballots),
    // whereas `ShaderStage::Pixel` without `modifies_exec` has helper lanes with `EXEC = 0` and
    // MUST NOT elide `s_and_b32 s6, exec_lo, s4`.
    let mut wd = Vec::new();
    wd.extend(a("v_cmp_lt_u32", Some(Arg::S(4)), &[Arg::V(0), Arg::Code(128 + 16)]));
    wd.extend(a("s_and_b32", Some(Arg::S(6)), &[Arg::S(126), Arg::S(4)]));
    wd.extend(a("v_cndmask_b32", Some(Arg::V(1)), &[Arg::Code(128 + 10), Arg::Code(128 + 20), Arg::S(6)]));
    wd.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(130), Arg::V(0)]));
    wd.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    wd.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
    wd.extend([0xDC70_8000, 0x007D_0106]);
    wd.push(S_ENDPGM);
    let bytes_d = words_to_bytes(&wd);
    let base_d = translate_gfx10_to_spirv(
        &bytes_d,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            dispatch_threads: true,
            workgroup_size: [32, 1, 1],
            vgprs: 10,
            target: Target {
                nvidia_shapes: false,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    let nv_d = translate_gfx10_to_spirv(
        &bytes_d,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            dispatch_threads: true,
            workgroup_size: [32, 1, 1],
            vgprs: 10,
            target: Target {
                nvidia_shapes: true,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&nv_d.as_bytes());
    assert!(
        count_op(&nv_d.words, ops::OP_GROUP_NON_UNIFORM_BALLOT) + 2
            <= count_op(&base_d.words, ops::OP_GROUP_NON_UNIFORM_BALLOT),
        "dispatch_threads=true Compute must elide the lane-only v_cmp ballots via real exec_active"
    );

    let base_px = translate_gfx10_to_spirv(
        &bytes_d,
        &ShaderOptions {
            stage: ShaderStage::Pixel,
            wave64: false,
            vgprs: 10,
            target: Target {
                nvidia_shapes: false,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    let nv_px = translate_gfx10_to_spirv(
        &bytes_d,
        &ShaderOptions {
            stage: ShaderStage::Pixel,
            wave64: false,
            vgprs: 10,
            target: Target {
                nvidia_shapes: true,
                ..Target::default()
            },
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&nv_px.as_bytes());
    assert_eq!(
        count_op(&nv_px.words, ops::OP_GROUP_NON_UNIFORM_BALLOT),
        count_op(&base_px.words, ops::OP_GROUP_NON_UNIFORM_BALLOT),
        "Pixel without modifies_exec must not elide s_and_b32 with exec_lo"
    );
}

#[test]
fn paired_intra_half_ops_safe_on_partial_mesh_warp() {
    // 48-thread Mesh workgroup under Wave64::Paired (with and without guarded_lane_shuffle):
    // warp 0 has 32 invocations (lanes 0..31) and warp 1 has 16 invocations (lanes 32..47).
    // Every intra-half shuffle targeting lanes 48..63 must avoid reading inactive invocations
    // (`simt::run_workgroup` panics on any shuffle from an inactive invocation) and return
    // zero or preserved vdst as required.
    const OUT: u64 = 0x2000_0000;
    let mut words: Vec<u32> = Vec::new();
    words.extend(op("s_mov_b32", Some(Arg::S(8)), &[Arg::Lit(0x7654_3210)]));
    words.extend(op("s_mov_b32", Some(Arg::S(9)), &[Arg::Lit(0xFEDC_BA98)]));
    words.extend(op("v_add_nc_u32", Some(Arg::V(1)), &[Arg::Lit(0x1000), Arg::V(0)]));
    // v2 = (v0 ^ 16) << 2: swaps rows 0 <-> 1 in warp 0; targets inactive lanes 16..31 in warp 1.
    words.extend(op("v_xor_b32", Some(Arg::V(2)), &[Arg::Lit(16), Arg::V(0)]));
    words.extend(op("v_lshlrev_b32", Some(Arg::V(2)), &[Arg::Code(130), Arg::V(2)]));
    for dst in 6u8..=11 {
        words.extend(op("v_or_b32", Some(Arg::V(dst)), &[Arg::Lit(0xDEAD_0000), Arg::V(0)]));
    }

    // 0: ds_bpermute_b32 v6, v2, v1
    words.extend([0xD800_0000 | (0x0B3 << 18), 2 | (1 << 8) | (6 << 24)]);
    words.extend(op("v_and_b32", Some(Arg::V(3)), &[Arg::Lit(0x1E), Arg::V(0)]));
    words.extend(op("v_lshlrev_b32", Some(Arg::V(3)), &[Arg::Code(130), Arg::V(3)]));
    words.extend([0xD800_0000 | (0x0B2 << 18), 3 | (1 << 8) | (7 << 24)]);
    // 2: ds_swizzle_b32 v8, v1 offset:0x401F (bitmode lane ^ 16 within 32-lane half)
    words.extend([0xD800_0000 | (0x035 << 18) | 0x401F, 1 | (8 << 24)]);
    // 3: v_permlanex16_b32 v9, v1, s8, s9 (fi=0, bound_ctrl=0 -> preserve sentinel)
    words.extend([0xD778_0000 | 9, (256 + 1) | (8 << 9) | (9 << 18)]);
    // 4: v_permlanex16_b32 v10, v1, s8, s9 bound_ctrl:1 (fi=0, bound_ctrl=1 -> 0)
    words.extend([0xD778_0000 | (2 << 11) | 10, (256 + 1) | (8 << 9) | (9 << 18)]);
    // 5: v_permlanex16_b32 v11, v1, s8, s9 fi:1 (fi=1, bound_ctrl=0 -> preserve sentinel on OOB)
    words.extend([0xD778_0000 | (1 << 11) | 11, (256 + 1) | (8 << 9) | (9 << 18)]);

    words.extend(op("v_lshlrev_b32", Some(Arg::V(4)), &[Arg::Code(130), Arg::V(0)]));
    words.extend(op("v_add_nc_u32", Some(Arg::V(4)), &[Arg::Lit(OUT as u32), Arg::V(4)]));
    words.extend(op("v_mov_b32", Some(Arg::V(5)), &[Arg::Lit((OUT >> 32) as u32)]));
    for (slot, reg) in (6u32..=11).enumerate() {
        let off = (slot as u32) * 0x100;
        words.extend([0xDC70_8000 | off, 0x007D_0000 | (reg << 8) | 4]);
    }
    words.push(S_ENDPGM);
    let code = words_to_bytes(&words);

    let want_zero = |lane: u32| if lane < 32 { 0x1000 + (lane ^ 16) } else { 0 };
    let want_scatter = |lane: u32| if lane & 1 == 0 { 0x1001 + lane } else { 0 };
    let want_keep = |lane: u32| {
        if lane < 32 {
            0x1000 + (lane ^ 16)
        } else {
            0xDEAD_0000 | lane
        }
    };
    let expected: [(&str, &dyn Fn(u32) -> u32); 6] = [
        ("ds_bpermute_b32", &want_zero),
        ("ds_permute_b32", &want_scatter),
        ("ds_swizzle_b32", &want_zero),
        ("v_permlanex16_preserve", &want_keep),
        ("v_permlanex16_zero", &want_zero),
        ("v_permlanex16_fi_preserve", &want_keep),
    ];
    for guarded in [false, true] {
        let opts = ShaderOptions {
            stage: ShaderStage::Mesh,
            wave64: true,
            vgprs: 16,
            user_sgpr_count: 4,
            workgroup_size: [48, 1, 1],
            mesh_max_vertices: 48,
            mesh_max_primitives: 48,
            target: Target {
                wave64: Wave64::Paired,
                guarded_lane_shuffle: guarded,
                ..Target::default()
            },
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        let mut mem = HashMap::new();
        simt::run_workgroup(&compiled.words, 48, &mut mem);
        for (slot, (label, want)) in expected.iter().enumerate() {
            let base = OUT + (slot as u64) * 0x100;
            let got: Vec<u32> = (0..48u64).map(|lane| mem[&(base + 4 * lane)]).collect();
            let want: Vec<u32> = (0..48u32).map(want).collect();
            assert_eq!(got, want, "partial mesh warp {label} (guarded={guarded})");
        }
    }
}

#[test]
fn paired_uniform_w64_mesh_hoists_multi_exit_loop_and_dispatch() {
    let op = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let sop1 = |code: u32, dst: u32, src: u32| 0xBE80_0000u32 | (dst << 16) | (code << 8) | src;
    let sopp = |code: u32, imm: i16| 0xBF80_0000u32 | (code << 16) | u32::from(imm as u16);
    const OUT: u64 = 0x2000_0000;

    // 128-thread Mesh shader (2 Wave64s) with a top-level `If(s_cbranch_execz)` containing a
    // multi-exit loop (`Exit(0)` for wave 0 on iter 1, `Exit(1)` for wave 1 on iter 2) followed
    // by a `Region::Dispatch` where both exit arms contain cross-half yields (`v_readfirstlane_b32`).
    let mut w: Vec<u32> = Vec::new();
    w.extend(op("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x5555)]));
    w.extend(op("s_mov_b32", Some(Arg::S(8)), &[Arg::Lit(2)]));
    // Outer `If(s_cbranch_execz)`: active on lanes 0..95 (wave 0 full, wave 1 half, lanes 96..127 off).
    w.extend(op("v_cmp_gt_u32", None, &[Arg::Lit(96), Arg::V(0)]));
    w.push(sop1(0x24, 10, 106)); // s_and_saveexec_b64 s[10:11], vcc
    let br_outer = w.len();
    w.push(sopp(0x08, 0)); // s_cbranch_execz -> join_outer

    // Multi-exit loop inside hoisted arm:
    let loop_hdr = w.len();
    w.extend(op("v_readfirstlane_b32", Some(Arg::S(4)), &[Arg::V(0)])); // wave 0 -> 0, wave 1 -> 64
    // Two independent FMAs in the hoisted arm exercise `fused_grouping` before a yield.
    w.extend(op("v_fma_f32", Some(Arg::V(6)), &[Arg::V(0), Arg::V(0), Arg::V(0)]));
    w.extend(op("v_fma_f32", Some(Arg::V(7)), &[Arg::V(0), Arg::V(0), Arg::V(0)]));
    w.extend(op("s_cmp_eq_u32", None, &[Arg::S(4), Arg::Code(128)]));
    let br_exit0 = w.len();
    w.push(sopp(0x05, 0)); // s_cbranch_scc1 -> exit0 (wave 0 takes Exit(0))
    w.extend(op("v_add_nc_u32", Some(Arg::V(2)), &[Arg::Lit(10), Arg::V(2)]));
    w.extend(op("s_add_u32", Some(Arg::S(8)), &[Arg::S(8), Arg::Lit(u32::MAX)]));
    w.extend(op("s_cmp_eq_u32", None, &[Arg::S(8), Arg::Code(128)]));
    let br_exit1 = w.len();
    w.push(sopp(0x05, 0)); // s_cbranch_scc1 -> exit1 (wave 1 takes Exit(1) on iter 2)
    let br_back = w.len();
    w.push(sopp(0x02, (loop_hdr as i64 - br_back as i64 - 1) as i16)); // s_branch -> loop_hdr

    // Dispatch arm 0 (wave 0): cross-half yield + distinct write
    let exit0 = w.len();
    w[br_exit0] = sopp(0x05, (exit0 as i64 - br_exit0 as i64 - 1) as i16);
    w.extend(op("v_add_nc_u32", Some(Arg::V(3)), &[Arg::Lit(1000), Arg::V(0)]));
    w.extend(op("v_readfirstlane_b32", Some(Arg::S(5)), &[Arg::V(3)])); // reads 1000
    w.extend(op("v_add_nc_u32", Some(Arg::V(2)), &[Arg::S(5), Arg::V(0)]));
    let br_done0 = w.len();
    w.push(sopp(0x02, 0)); // s_branch -> join_outer

    // Dispatch arm 1 (wave 1): cross-half yield + distinct write
    let exit1 = w.len();
    w[br_exit1] = sopp(0x05, (exit1 as i64 - br_exit1 as i64 - 1) as i16);
    w.extend(op("v_add_nc_u32", Some(Arg::V(3)), &[Arg::Lit(2000), Arg::V(0)]));
    w.extend(op("v_readfirstlane_b32", Some(Arg::S(5)), &[Arg::V(3)])); // reads 2064
    w.extend(op("v_add_nc_u32", Some(Arg::V(2)), &[Arg::S(5), Arg::V(2)]));

    let join_outer = w.len();
    w[br_outer] = sopp(0x08, (join_outer as i64 - br_outer as i64 - 1) as i16);
    w[br_done0] = sopp(0x02, (join_outer as i64 - br_done0 as i64 - 1) as i16);
    w.push(sop1(0x04, 126, 10)); // s_mov_b64 exec, s[10:11]
    w.push(sopp(0x0A, 0)); // s_barrier
    w.extend(op("v_lshlrev_b32", Some(Arg::V(4)), &[Arg::Code(130), Arg::V(0)]));
    w.extend(op("v_add_nc_u32", Some(Arg::V(4)), &[Arg::Lit(OUT as u32), Arg::V(4)]));
    w.extend(op("v_mov_b32", Some(Arg::V(5)), &[Arg::Lit((OUT >> 32) as u32)]));
    w.extend([0xDC70_8000, 0x007D_0000 | (2 << 8) | 4]); // global_store_dword v[4:5], v2
    // Keep v6/v7 live so fp_clean does not elide their fused_tiny settlement.
    w.extend([0xDC70_8000 | 0x400, 0x007D_0000 | (6 << 8) | 4]);
    w.extend([0xDC70_8000 | 0x800, 0x007D_0000 | (7 << 8) | 4]);
    w.push(S_ENDPGM);

    let opts = ShaderOptions {
        stage: ShaderStage::Mesh,
        wave64: true,
        vgprs: 16,
        user_sgpr_count: 4,
        workgroup_size: [128, 1, 1],
        mesh_max_vertices: 128,
        mesh_max_primitives: 128,
        target: Target {
            wave64: Wave64::Paired,
            ..super::denormals::nvidia()
        },
        ..ShaderOptions::default()
    };
    let (res, census) = uniform_w64_census(&words_to_bytes(&w), &opts);
    let compiled = res.unwrap();
        // CullPrimitiveEXT is an OpTypeArray of bool (VUID-...-07036 allows it); spirv-val
    // before SPIRV-Tools #6155 wrongly asks for a scalar bool: known false positive.
    assert_spirv_valid_except(&compiled.as_bytes(), &["VUID-CullPrimitiveEXT-CullPrimitiveEXT-07036"]);
    assert_eq!(
        census.path, "uniform_w64",
        "multi-exit hoisted loop + dispatch must graduate to uniform_w64 (refused: {})",
        census.refused
    );
    // The two independent `v_fma_f32` instructions inside the hoisted arm must group their
    // `fused_tiny` calls into a single selection block (no `OpLabel` between the two calls).
    let ft_id = named_id(&compiled.words, OP_NAME, "fused_tiny").expect("fused_tiny helper");
    let mut ft_blocks = Vec::new();
    let mut cur_blk = 0u32;
    for (op_code, a) in spirv_ops(&compiled.words) {
        if op_code == OP_LABEL {
            cur_blk = a[0];
        } else if op_code == OP_FUNCTION_CALL && a.get(2) == Some(&ft_id) {
            ft_blocks.push(cur_blk);
        }
    }
    assert_eq!(ft_blocks.len(), 2, "expected 2 fused_tiny calls: {ft_blocks:?}");
    assert_eq!(
        ft_blocks[0], ft_blocks[1],
        "independent hoisted-arm FMAs must share one fused_group selection block"
    );
    let mut mem = HashMap::new();
    simt::run_workgroup(&compiled.words, 128, &mut mem);
    for lane in 0..128u32 {
        let want = if lane < 64 {
            1000 + lane
        } else if lane < 96 {
            0x5555 + 20 + 2064
        } else {
            0x5555
        };
        assert_eq!(mem[&(OUT + 4 * u64::from(lane))], want, "mesh lane {lane}");
    }
}

#[test]
fn paired_structured_w64_compute_uses_local_half_and_loop_recursion() {
    // Arrange
    let op = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let sop1 = |op_code: u32, dst: u32, src: u32| 0xBE80_0000u32 | (dst << 16) | (op_code << 8) | src;
    let sopp = |code: u32, imm: i16| vec![0xBF80_0000 | (code << 16) | u32::from(imm as u16)];
    const OUT: u64 = 0x2000_0000;
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        vgprs: 16,
        user_sgpr_count: 4,
        workgroup_size: [128, 1, 1],
        target: paired_target(),
        ..ShaderOptions::default()
    };
    let append_store_v1 = |w: &mut Vec<u32>| {
        w.extend(op("v_lshlrev_b32", Some(Arg::V(4)), &[Arg::Code(130), Arg::V(0)]));
        w.extend(op("v_add_nc_u32", Some(Arg::V(4)), &[Arg::Lit(OUT as u32), Arg::V(4)]));
        w.extend(op("v_mov_b32", Some(Arg::V(5)), &[Arg::Lit((OUT >> 32) as u32)]));
        w.extend([0xDC70_8000, 0x007D_0000 | (1 << 8) | 4]); // global_store_dword v[4:5], v1
        w.push(S_ENDPGM);
    };

    // Case 1: Non-coop structured 128-thread Wave64 compute shader with a half-local diamond
    // (`40 > v0`) followed by a cross-half `v_readfirstlane_b32`. Wave 0 (lanes 0..63) diverges
    // across both halves; Wave 1 (lanes 64..127) skips the diamond entirely.
    let mut seq_words: Vec<u32> = Vec::new();
    seq_words.extend(op("v_mov_b32", Some(Arg::V(1)), &[Arg::V(0)]));
    seq_words.extend(op("v_cmp_gt_u32", None, &[Arg::Lit(40), Arg::V(0)]));
    seq_words.push(sop1(0x24, 4, 106)); // s_and_saveexec_b64 s[4:5], vcc
    let br_idx = seq_words.len();
    seq_words.extend(sopp(0x08, 0)); // s_cbranch_execz -> join
    seq_words.extend(op("v_add_nc_u32", Some(Arg::V(1)), &[Arg::Lit(100), Arg::V(1)]));
    let join_idx = seq_words.len();
    seq_words[br_idx] = sopp(0x08, (join_idx as i64 - br_idx as i64 - 1) as i16)[0];
    seq_words.push(sop1(0x04, 126, 4)); // s_mov_b64 exec, s[4:5]
    seq_words.extend(op("v_readfirstlane_b32", Some(Arg::S(6)), &[Arg::V(1)]));
    seq_words.extend(op("v_add_nc_u32", Some(Arg::V(1)), &[Arg::S(6), Arg::V(1)]));
    append_store_v1(&mut seq_words);

    // Case 2: Structured loop containing both an inner half-local diamond and a cross-half
    // `v_readfirstlane_b32` (preventing the whole loop from becoming half-local). Recursion into
    // `Region::Loop` must still keep the inner diamond half-local.
    let mut loop_words: Vec<u32> = Vec::new();
    loop_words.extend(op("s_mov_b32", Some(Arg::S(8)), &[Arg::Lit(2)]));
    loop_words.extend(op("v_mov_b32", Some(Arg::V(1)), &[Arg::V(0)]));
    let loop_hdr = loop_words.len();
    loop_words.extend(op("v_cmp_gt_u32", None, &[Arg::Lit(40), Arg::V(0)]));
    loop_words.push(sop1(0x24, 4, 106)); // s_and_saveexec_b64 s[4:5], vcc
    let lbr_idx = loop_words.len();
    loop_words.extend(sopp(0x08, 0)); // s_cbranch_execz -> ljoin
    loop_words.extend(op("v_add_nc_u32", Some(Arg::V(1)), &[Arg::Lit(10), Arg::V(1)]));
    let ljoin_idx = loop_words.len();
    loop_words[lbr_idx] = sopp(0x08, (ljoin_idx as i64 - lbr_idx as i64 - 1) as i16)[0];
    loop_words.push(sop1(0x04, 126, 4)); // s_mov_b64 exec, s[4:5]
    loop_words.extend(op("v_readfirstlane_b32", Some(Arg::S(6)), &[Arg::V(1)]));
    loop_words.extend(op("v_add_nc_u32", Some(Arg::V(1)), &[Arg::S(6), Arg::V(1)]));
    loop_words.extend(op("s_add_u32", Some(Arg::S(8)), &[Arg::S(8), Arg::Lit(u32::MAX)]));
    loop_words.extend(op("s_cmp_gt_u32", None, &[Arg::S(8), Arg::Code(128)]));
    let back_idx = loop_words.len();
    loop_words.extend(sopp(0x05, (loop_hdr as i64 - back_idx as i64 - 1) as i16));
    append_store_v1(&mut loop_words);

    // Case 3: Soundness negative case exercising `exit_reconverges`. The leading diamond (`items[0]`)
    // narrows `exec` to `v0 >= 40` (only active in the high half of Wave 0) and leaves `exec`
    // narrowed on exit; the following `Region::Block` (`items[1]`) runs `v_readfirstlane_b32`
    // before restoring `exec`. `step_region` succeeds on `items[0]`, so `exit_reconverges` must
    // reject `items[0]` because non-uniform `exec` is live into `items[1]`.
    let mut cross_words: Vec<u32> = Vec::new();
    cross_words.extend(op("v_mov_b32", Some(Arg::V(1)), &[Arg::V(0)]));
    cross_words.extend(op("v_cmp_le_u32", None, &[Arg::Lit(40), Arg::V(0)]));
    cross_words.push(sop1(0x24, 4, 106)); // s_and_saveexec_b64 s[4:5], vcc
    let cbr_idx = cross_words.len();
    cross_words.extend(sopp(0x08, 0)); // s_cbranch_execz -> cjoin
    cross_words.extend(op("v_add_nc_u32", Some(Arg::V(1)), &[Arg::Lit(100), Arg::V(1)]));
    let cjoin_idx = cross_words.len();
    cross_words[cbr_idx] = sopp(0x08, (cjoin_idx as i64 - cbr_idx as i64 - 1) as i16)[0];
    cross_words.extend(op("v_readfirstlane_b32", Some(Arg::S(6)), &[Arg::V(1)]));
    cross_words.push(sop1(0x04, 126, 4)); // s_mov_b64 exec, s[4:5]
    cross_words.extend(op("v_add_nc_u32", Some(Arg::V(1)), &[Arg::S(6), Arg::V(1)]));
    append_store_v1(&mut cross_words);

    struct Case<'a> {
        name: &'a str,
        words: Vec<u32>,
        want_syncs: usize,
        sync_msg: &'a str,
        want_lane: fn(u32) -> u32,
    }
    let cases = [
        Case {
            name: "seq_diamond",
            words: seq_words,
            want_syncs: 1,
            sync_msg: "the half-local diamond must add no w64_pair_sync (only v_readfirstlane_b32 syncs)",
            want_lane: |lane| {
                let base = if lane < 40 { lane + 100 } else { lane };
                let wave_first = if lane < 64 { 100 } else { 64 };
                base + wave_first
            },
        },
        Case {
            name: "loop_inner_diamond",
            words: loop_words,
            want_syncs: 1,
            sync_msg: "the inner half-local diamond inside the loop must add no w64_pair_sync",
            want_lane: |lane| {
                if lane < 64 {
                    // iter 1: v1 = lane + add, lane0 = 10 -> v1 += 10
                    // iter 2: v1 += add, lane0 = 30 -> v1 += 30
                    let add = if lane < 40 { 10 } else { 0 };
                    lane + add + 10 + add + 30
                } else {
                    // Wave 1 skips the diamond: iter 1 adds lane64 (64), iter 2 adds lane64 (128).
                    lane + 64 + 128
                }
            },
        },
        Case {
            name: "exit_reconverges_rejects_live_exec",
            words: cross_words,
            want_syncs: 2,
            sync_msg: "narrowed exec live into v_readfirstlane_b32 must keep both the ballot and readfirstlane cross-half",
            want_lane: |lane| {
                if lane < 40 {
                    lane + 140
                } else if lane < 64 {
                    lane + 100 + 140
                } else {
                    // Wave 1 has all lanes >= 40: v1 = lane + 100, lane64 = 164 -> v1 += 164.
                    lane + 100 + 164
                }
            },
        },
    ];

    for case in cases {
        // Act
        let compiled = translate_gfx10_to_spirv(&words_to_bytes(&case.words), &opts).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        let syncs = count_named_fn_calls(&compiled.words, "w64_pair_sync");
        let mut mem = HashMap::new();
        simt::run_workgroup(&compiled.words, 128, &mut mem);

        // Assert
        assert_eq!(syncs, case.want_syncs, "{}: {}", case.name, case.sync_msg);
        for lane in 0..128u32 {
            assert_eq!(
                mem[&(OUT + 4 * u64::from(lane))],
                (case.want_lane)(lane),
                "{} lane {lane}",
                case.name
            );
        }
    }
}
