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
use super::{assert_spirv_valid, simt, words_to_bytes};

const S_ENDPGM: u32 = 0xBF81_0000;

fn op(name: &str, dst: Option<Arg>, src: &[Arg]) -> Vec<u32> {
    assemble(name, dst, src, Mods::default()).unwrap_or_else(|| panic!("assemble {name}"))
}

fn paired_target() -> Target {
    Target {
        wave64: Wave64::Paired,
        ..Target::default()
    }
}

fn spirv_count_op(words: &[u32], opcode: u32) -> usize {
    let mut i = 5;
    let mut count = 0;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = words[i] & 0xFFFF;
        if wc == 0 {
            break;
        }
        if op == opcode {
            count += 1;
        }
        i += wc;
    }
    count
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
    let plan_mask = super::super::execflow::plan_region(&cfg_mask.blocks[0].insts, 1, true, false, false, true).unwrap();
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
    let plan_data = super::super::execflow::plan_region(&cfg_data.blocks[0].insts, 1, true, false, false, true).unwrap();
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
        super::super::execflow::plan_region(&cfg_overlap.blocks[0].insts, 1, true, false, false, true).unwrap();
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
        spirv_count_op(&compiled.words, ops::OP_ATOMIC_I_ADD),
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
    let mut switch_cases = 0usize;
    let mut i = 5;
    while i < compiled.words.len() {
        let wc = (compiled.words[i] >> 16) as usize;
        let op = compiled.words[i] & 0xFFFF;
        if op == ops::OP_SWITCH {
            switch_cases += wc.saturating_sub(3) / 2;
        }
        i += wc.max(1);
    }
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

    let count_op = |words: &[u32], target: u32| -> usize {
        let mut n = 0usize;
        let mut i = 5;
        while i < words.len() {
            let wc = (words[i] >> 16) as usize;
            let op = words[i] & 0xFFFF;
            if op == target {
                n += 1;
            }
            i += wc.max(1);
        }
        n
    };
    let count_cases = |words: &[u32]| {
        let mut cases = 0usize;
        let mut i = 5;
        while i < words.len() {
            let wc = (words[i] >> 16) as usize;
            let op = words[i] & 0xFFFF;
            if op == ops::OP_SWITCH {
                cases += wc.saturating_sub(3) / 2;
            }
            i += wc.max(1);
        }
        cases
    };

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
    let count = |op: u32| {
        let mut n = 0usize;
        let mut i = 5;
        while i < compiled.words.len() {
            let wc = (compiled.words[i] >> 16) as usize;
            if compiled.words[i] & 0xFFFF == op {
                n += 1;
            }
            i += wc.max(1);
        }
        n
    };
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
        let mut n = 0usize;
        let mut i = 5;
        while i < words.len() {
            let wc = (words[i] >> 16) as usize;
            if words[i] & 0xFFFF == OP_VARIABLE && words.get(i + 3) == Some(&SC_WORKGROUP) {
                n += 1;
            }
            i += wc.max(1);
        }
        n
    };
    let loop_merges = |words: &[u32]| {
        let mut n = 0usize;
        let mut i = 5;
        while i < words.len() {
            let wc = (words[i] >> 16) as usize;
            if words[i] & 0xFFFF == OP_LOOP_MERGE {
                n += 1;
            }
            i += wc.max(1);
        }
        n
    };
    let mut vars = Vec::new();
    for nested in [false, true] {
        let code = words_to_bytes(&s44b_hoisted_execz_mesh_words_with(nested));
        let (compiled, census) = uniform_w64_census(&code, &opts);
        let compiled = compiled.unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        assert_eq!(census.path, "uniform_w64", "nested={nested} refused: {}", census.refused);
        // One (or two nested) workgroup-uniform loops + 1 primitive default-cull loop from `init_mesh_outputs_uniform`.
        assert_eq!(loop_merges(&compiled.words), if nested { 3 } else { 2 });
        vars.push(workgroup_vars(&compiled.words));
    }
    assert_eq!(vars[1], vars[0] + 1, "the inner loop must get its own exit-slot array: {vars:?}");
}

fn count_named_fn_calls(words: &[u32], fn_name: &str) -> usize {
    let mut target_id = None;
    let mut i = 5usize;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = words[i] & 0xFFFF;
        if op == OP_NAME && wc >= 3 {
            let bytes: Vec<u8> = words[i + 2..i + wc]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .take_while(|&b| b != 0)
                .collect();
            if bytes == fn_name.as_bytes() {
                target_id = Some(words[i + 1]);
                break;
            }
        }
        i += wc.max(1);
    }
    let Some(fn_id) = target_id else {
        return 0;
    };
    let mut calls = 0usize;
    let mut i = 5usize;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = words[i] & 0xFFFF;
        if op == OP_FUNCTION_CALL && words.get(i + 3) == Some(&fn_id) {
            calls += 1;
        }
        i += wc.max(1);
    }
    calls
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
                spirv_count_op(&compiled.words, ops::OP_ATOMIC_I_ADD),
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
    let mut out = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let word = words[i];
        let count = (word >> 16) as usize;
        let op = word & 0xFFFF;
        assert!(count > 0 && i + count <= words.len(), "malformed SPIR-V stream");
        if op == opcode {
            out.push(&words[i..i + count]);
        }
        i += count;
    }
    out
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
