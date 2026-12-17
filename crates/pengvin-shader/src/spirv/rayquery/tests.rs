use std::io::Read;

use super::*;
use crate::dxbc::{Container, FourCC};
use crate::native::HwStage;
use crate::spirv::ops::*;
use crate::spirv::tests::{spirv_insts, spirv_ops};
use crate::spirv::{RayNodes, ShaderOptions, Target, translate_gfx10_to_spirv};

fn spirv_val(words: &[u32]) -> Result<(), String> {
    use crate::spirv::tests::{validate_spirv, words_to_bytes};
    validate_spirv(&words_to_bytes(words), "vulkan1.4")
}

fn spirv_opcodes(words: &[u32]) -> Vec<u32> {
    spirv_ops(words).map(|(op, _)| op).collect()
}

fn extract_shader_name(container: &[u8]) -> String {
    for i in 0..container.len().saturating_sub(4) {
        if &container[i..i + 3] == b"CS_" {
            let end = container[i..]
                .iter()
                .position(|&b| !(b.is_ascii_alphanumeric() || b == b'_'))
                .map_or(container.len(), |n| i + n);
            if (6..=120).contains(&(end - i))
                && let Ok(s) = std::str::from_utf8(&container[i..end])
            {
                return s.to_owned();
            }
        }
    }
    String::from("<unnamed>")
}

fn known_shaders_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    let p = std::path::PathBuf::from(home)
        .join(".cache/pengvin/cache-pareto/pipelines/known-shaders.bin");
    p.exists().then_some(p)
}

#[test]
#[ignore = "external: translates and validates every RT shader of the title's cached known-shaders.bin"]
fn lift_and_validate_all_cached_rt_shaders() {
    let path = known_shaders_path().expect("no cached known-shaders.bin");
    let mut buf = Vec::new();
    std::fs::File::open(&path)
        .unwrap()
        .read_to_end(&mut buf)
        .unwrap();

    let mut pos = 0usize;
    let mut total_bvh64 = 0usize;
    let mut total_bvh32 = 0usize;
    let mut lifted_shaders = 0usize;
    let mut lifted_queries = 0usize;
    let mut pos_fetch_shaders = 0usize;
    let mut sw_fallback_shaders = 0usize;
    let mut validated = 0usize;
    let mut validated_paired_nvidia = 0usize;
    let mut skipped_names: Vec<(String, &'static str, bool, [u32; 3])> = Vec::new();
    let mut failed_translate: Vec<(String, String)> = Vec::new();
    let mut failed_validate: Vec<(String, String)> = Vec::new();

    while pos + 37 <= buf.len() {
        let stage = buf[pos];
        let len = u32::from_le_bytes(buf[pos + 33..pos + 37].try_into().unwrap()) as usize;
        pos += 37;
        if pos + len > buf.len() {
            break;
        }
        let container = &buf[pos..pos + len];
        pos += len;
        if stage != 5 {
            continue;
        }
        let Ok(c) = Container::parse(container) else {
            continue;
        };
        let Some(dxil_part) = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) else {
            continue;
        };
        let Ok(progs) = crate::native_programs(dxil_part.data) else {
            continue;
        };
        let Some(native) = progs.into_iter().find(|p| p.stage == HwStage::Cs) else {
            continue;
        };
        let Ok(insts) = crate::gfx10::decode(&native.code) else {
            continue;
        };
        let has_bvh64 = insts
            .iter()
            .any(|i| i.name() == Some("image_bvh64_intersect_ray"));
        let has_bvh32 = insts
            .iter()
            .any(|i| i.name() == Some("image_bvh_intersect_ray"));
        if !has_bvh64 && !has_bvh32 {
            continue;
        }
        if has_bvh64 {
            total_bvh64 += 1;
        }
        if has_bvh32 {
            total_bvh32 += 1;
        }

        let name = extract_shader_name(container);
        let mut opts = ShaderOptions::from_native(&native);
        opts.target.ray_nodes = RayNodes::Structures;
        opts.strip_custom_ext_for_validation = true;

        let mut cfg = Cfg::build(&native.code, opts.wave64, opts.vgprs).unwrap();
        let plan = analyze(&cfg, opts.wave64);
        for q in &plan.query_list {
            if let Some(cb) = &q.callback {
                let check_inst = |orig_b: usize, ins: &crate::gfx10::Instruction| {
                    if plan.dead_sites.contains_key(&(orig_b, ins.offset))
                        && !plan.attr_loads.contains_key(&(orig_b, ins.offset))
                    {
                        let op = ins.name().unwrap_or("");
                        assert!(
                            !op.starts_with("global_load_") && !op.starts_with("s_load_"),
                            "{name}: dead load `{op}` at B{orig_b}@{:#x} leaked into callback",
                            ins.offset
                        );
                    }
                };
                match &cb.body {
                    CallbackBody::Inline { orig_block, insts } => {
                        for ins in insts {
                            check_inst(*orig_block, ins);
                        }
                    }
                    CallbackBody::Blocks { sub_cfg } => {
                        for (sb, blk) in sub_cfg.cfg.blocks.iter().enumerate() {
                            let orig_b = sub_cfg.orig_block_ids[sb];
                            for ins in &blk.insts {
                                check_inst(orig_b, ins);
                            }
                        }
                    }
                }
            }
        }
        plan.apply_to_cfg(&mut cfg, opts.wave64);
        for (b, blk) in cfg.blocks.iter().enumerate() {
            for ins in &blk.insts {
                if plan.dead_sites.contains_key(&(b, ins.offset))
                    && !plan.attr_loads.contains_key(&(b, ins.offset))
                {
                    let op = ins.name().unwrap_or("");
                    assert!(
                        !op.starts_with("global_load_") && !op.starts_with("s_load_"),
                        "{name}: dead load `{op}` at B{b}@{:#x} leaked into surviving CFG",
                        ins.offset
                    );
                }
            }
        }

        let exec_in = crate::spirv::execflow::analyze(
            &cfg,
            opts.wave64,
            false,
            opts.dispatch_threads,
            &plan,
        );
        let exec_vgpr_in =
            crate::spirv::execflow::vgpr_live_in(&cfg, &exec_in, opts.wave64, false, &plan);
        let (s_in_rq, s_out_rq, _, _) = cfg.compute_sgpr_liveness(opts.wave64, |b, u, su| {
            let mut v_ignored = [false; 256];
            plan.collect_block_reads(b, opts.wave64, u, &mut v_ignored, su);
        });
        let (v_in_rq, v_out_rq) =
            cfg.compute_vgpr_liveness(opts.wave64, false, &exec_in, |b, u| {
                let mut s_ignored = [false; 128];
                let mut scc_ignored = false;
                plan.collect_block_reads(b, opts.wave64, &mut s_ignored, u, &mut scc_ignored);
            });
        let obs_rq =
            cfg.compute_vgpr_inactive_obs(opts.wave64, false, &exec_in, &v_out_rq, &plan);
        for (qidx, q) in plan.query_list.iter().enumerate() {
            let hb = q.header;
            let preds: Vec<usize> = (0..cfg.blocks.len())
                .filter(|&b| cfg.successors(b).contains(&hb))
                .collect();
            for src in [q.tlas.base_lo, q.tlas.base_hi] {
                match src {
                    InputSrc::Reg(Reg::V(v)) => {
                        assert!(v_in_rq[hb][v as usize], "{name} Q{qidx}: v{v} dead at B{hb}");
                        assert!(
                            exec_vgpr_in[hb].contains(v),
                            "{name} Q{qidx}: execflow::vgpr_live_in marked v{v} dead at B{hb}"
                        );
                        for &p in &preds {
                            assert!(
                                v_out_rq[p][v as usize],
                                "{name} Q{qidx}: v{v} dead out of B{p}"
                            );
                            assert_eq!(
                                (obs_rq[p][(v as usize) >> 6] >> ((v as usize) & 63)) & 1,
                                1,
                                "{name} Q{qidx}: v{v} not observed out of B{p}"
                            );
                        }
                    }
                    InputSrc::Reg(Reg::S(s)) if (s as usize) < 128 => {
                        assert!(s_in_rq[hb][s as usize], "{name} Q{qidx}: s{s} dead at B{hb}");
                        for &p in &preds {
                            assert!(
                                s_out_rq[p][s as usize],
                                "{name} Q{qidx}: s{s} dead out of B{p}"
                            );
                        }
                    }
                    _ => {}
                }
            }
        }

        for (arm_name, wave64_mode, nvidia) in [
            ("native", crate::spirv::Wave64::Native, false),
            ("paired+nvidia", crate::spirv::Wave64::Paired, true),
        ] {
            let mut opts = ShaderOptions::from_native(&native);
            opts.target.ray_nodes = RayNodes::Structures;
            opts.target.wave64 = wave64_mode;
            opts.target.nvidia_shapes = nvidia;
            opts.strip_custom_ext_for_validation = true;

            match translate_gfx10_to_spirv(&native.code, &opts) {
                Ok(compiled) => {
                    let ops = spirv_opcodes(&compiled.words);
                    let qcount = ops
                        .iter()
                        .filter(|&&op| op == OP_RAY_QUERY_INITIALIZE_KHR)
                        .count();
                    if arm_name == "native" {
                        if qcount == 0 {
                            skipped_names.push((
                                name.clone(),
                                if has_bvh64 { "bvh64" } else { "bvh32" },
                                opts.wave64,
                                opts.workgroup_size,
                            ));
                        } else {
                            lifted_shaders += 1;
                            lifted_queries += qcount;
                            assert!(
                                ops.contains(&OP_CONVERT_U_TO_ACCELERATION_STRUCTURE_KHR),
                                "{name}: lifted {qcount} queries without OpConvertUToAccelerationStructureKHR"
                            );
                            if ops.contains(
                                &OP_RAY_QUERY_GET_INTERSECTION_TRIANGLE_VERTEX_POSITIONS_KHR,
                            ) {
                                pos_fetch_shaders += 1;
                            }
                            if compiled.uses_bvh64 {
                                sw_fallback_shaders += 1;
                            }
                        }
                    } else {
                        assert!(
                            qcount > 0 && !compiled.uses_bvh64,
                            "{name} [{arm_name}]: expected lifted queries with zero SW fallback (qcount={qcount}, uses_bvh64={})",
                            compiled.uses_bvh64
                        );
                        let checks = inspect_tlas_key_stores(&compiled.words);
                        assert_eq!(
                            checks.len(),
                            plan.query_count(),
                            "{name} [{arm_name}]: emitted {} TLAS converts, expected {}",
                            checks.len(),
                            plan.query_count()
                        );
                        for c in &checks {
                            if let Some(v) = c.base_lo_var {
                                assert!(
                                    c.base_lo_stores_before_load > 0,
                                    "{name} [{arm_name}] Q{}: TLAS base_lo var %{v} has 0 OpStores before OpLoad",
                                    c.query_idx
                                );
                            }
                            if let Some(v) = c.base_hi_var {
                                assert!(
                                    c.base_hi_stores_before_load > 0,
                                    "{name} [{arm_name}] Q{}: TLAS base_hi var %{v} has 0 OpStores before OpLoad",
                                    c.query_idx
                                );
                            }
                        }
                    }
                    match spirv_val(&compiled.words) {
                        Ok(()) => {
                            if arm_name == "native" {
                                validated += 1;
                            } else {
                                validated_paired_nvidia += 1;
                            }
                        }
                        Err(e) => {
                            eprintln!("SPIRV-VAL FAIL [{name}][{arm_name}]: {e}");
                            failed_validate.push((format!("{name}[{arm_name}]"), e));
                        }
                    }
                }
                Err(e) => {
                    eprintln!("TRANSLATE FAIL [{name}][{arm_name}]: {e}");
                    failed_translate.push((format!("{name}[{arm_name}]"), e.to_string()));
                }
            }
        }
    }

    eprintln!(
        "SUMMARY: bvh64={total_bvh64} bvh32={total_bvh32} lifted_shaders={lifted_shaders}/{} lifted_queries={lifted_queries} pos_fetch_shaders={pos_fetch_shaders} sw_fallback_shaders={sw_fallback_shaders} validated_native={validated}/{} validated_paired_nvidia={validated_paired_nvidia}/{}",
        total_bvh64 + total_bvh32,
        total_bvh64 + total_bvh32,
        total_bvh64 + total_bvh32
    );
    for (name, kind, w64, wg) in &skipped_names {
        eprintln!("  UNLIFTED [{kind}] w64={w64} wg={wg:?}: {name}");
    }
    assert!(
        failed_translate.is_empty(),
        "translation failures: {failed_translate:?}"
    );
    assert!(
        failed_validate.is_empty(),
        "spirv-val failures: {failed_validate:?}"
    );
    assert_eq!(
        sw_fallback_shaders, 0,
        "expected zero software BVH fallbacks across all cached RT shaders"
    );
    assert_eq!(
        lifted_shaders,
        total_bvh64 + total_bvh32,
        "expected all cached RT shaders to lift cleanly"
    );
}

struct Gfx10Asm {
    words: Vec<u32>,
}

impl Gfx10Asm {
    fn new() -> Self {
        Self { words: Vec::new() }
    }

    fn pos(&self) -> usize {
        self.words.len()
    }

    fn bytes(&self) -> Vec<u8> {
        self.words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn push(&mut self, w: u32) {
        self.words.push(w);
    }

    fn sop2(&mut self, op: u32, sdst: u32, ssrc0: u32, ssrc1: u32, lit: Option<u32>) {
        self.push(0x8000_0000 | (op << 23) | (sdst << 16) | (ssrc1 << 8) | ssrc0);
        if let Some(l) = lit {
            self.push(l);
        }
    }

    fn sop1(&mut self, op: u32, sdst: u32, ssrc0: u32, lit: Option<u32>) {
        self.push(0xBE80_0000 | (sdst << 16) | (op << 8) | ssrc0);
        if let Some(l) = lit {
            self.push(l);
        }
    }

    fn sopc(&mut self, op: u32, ssrc0: u32, ssrc1: u32, lit: Option<u32>) {
        self.push(0xBF00_0000 | (op << 16) | (ssrc1 << 8) | ssrc0);
        if let Some(l) = lit {
            self.push(l);
        }
    }

    fn sopp(&mut self, op: u32, imm: i16) -> usize {
        let at = self.pos();
        self.push(0xBF80_0000 | (op << 16) | (imm as u16 as u32));
        at
    }

    fn patch_branch(&mut self, at: usize, target_word: usize) {
        let delta = (target_word as isize) - ((at + 1) as isize);
        let imm = i16::try_from(delta).expect("branch offset fits i16") as u16 as u32;
        self.words[at] = (self.words[at] & 0xFFFF_0000) | imm;
    }

    fn vop1(&mut self, op: u32, vdst: u32, src0: u32, lit: Option<u32>) {
        self.push(0x7E00_0000 | (vdst << 17) | (op << 9) | src0);
        if let Some(l) = lit {
            self.push(l);
        }
    }

    fn vop2(&mut self, op: u32, vdst: u32, src0: u32, vsrc1: u32, lit: Option<u32>) {
        self.push((op << 25) | (vdst << 17) | (vsrc1 << 9) | src0);
        if let Some(l) = lit {
            self.push(l);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn vop3(&mut self, op: u32, dst: u32, sdst: u32, src0: u32, src1: u32, src2: u32, neg: u32) {
        self.push(0xD400_0000 | (op << 16) | (sdst << 8) | dst);
        self.push((neg << 29) | (src2 << 18) | (src1 << 9) | src0);
    }

    #[allow(clippy::too_many_arguments)]
    fn vop3_lit(&mut self, op: u32, dst: u32, sdst: u32, src0: u32, src1: u32, src2: u32, lit: u32) {
        self.vop3(op, dst, sdst, src0, src1, src2, 0);
        self.push(lit);
    }

    fn global_load(&mut self, op: u32, vdst: u32, vaddr: u32, saddr: u32, off: u32) {
        self.push(0xDC00_8000 | (op << 18) | (off & 0xFFF));
        self.push((vdst << 24) | (saddr << 16) | vaddr);
    }

    fn global_store(&mut self, op: u32, vaddr: u32, vdata: u32, saddr: u32, off: u32) {
        self.push(0xDC00_8000 | (op << 18) | (off & 0xFFF));
        self.push((saddr << 16) | (vdata << 8) | vaddr);
    }

    fn bvh64(&mut self, vdst: u32, vaddr: u32, srsrc: u32) {
        let op = 0xE7u32;
        self.push(0xF000_0000 | ((op & 0x7F) << 18) | (0xF << 8) | ((op >> 7) & 1));
        self.push(((srsrc >> 2) << 16) | (vdst << 8) | vaddr);
    }
}

const fn vreg(n: u32) -> u32 {
    256 + n
}
const fn iconst(n: u32) -> u32 {
    128 + n
}

fn build_synthetic_bvh64_shader(with_callback: bool, wave64: bool) -> Vec<u8> {
    let mut a = Gfx10Asm::new();

    a.sop2(0x21, 6, 2, iconst(8), None);
    a.sop2(0x0E, 8, 2, 0xFF, Some(0xFFFF_FF00));
    a.sop2(0x0E, 9, 3, 0xFF, Some(0x0000_FFFF));

    a.vop2(0x1A, 1, iconst(8), 0, None); // v_lshlrev_b32 v1, 8, v0
    a.global_load(0x0E, 2, 1, 0, 0); // v[2:5] = orig_x, orig_y, orig_z, dir_x
    a.global_load(0x0E, 6, 1, 0, 16); // v[6:9] = dir_y, dir_z, tmax, pad

    a.vop1(0x01, 20, 6, None); // v_mov_b32 v20, s6 (`cur_base_lo` = tlas_base_lo)
    a.vop1(0x01, 21, 7, None); // v_mov_b32 v21, s7 (`cur_base_hi` = tlas_base_hi)
    a.vop1(0x01, 22, iconst(1), None); // v_mov_b32 v22, 1 (`cur_node`)
    a.vop1(0x01, 23, vreg(8), None); // v_mov_b32 v23, v8 (`tmax`)
    a.vop1(0x01, 24, iconst(0), None); // v_mov_b32 v24, 0 (`hit_inst`)
    a.vop1(0x01, 25, iconst(0), None); // v_mov_b32 v25, 0 (`hit_tri`)
    a.vop1(0x01, 26, iconst(0), None); // v_mov_b32 v26, 0 (`hit_u`)
    a.vop1(0x01, 27, iconst(0), None); // v_mov_b32 v27, 0 (`hit_v`)
    a.vop1(0x01, 28, 0xFF, Some(0xFF)); // v_mov_b32 v28, 0xff (`hit_ff`)
    a.vop1(0x01, 35, 0xFF, Some(0xFE)); // v_mov_b32 v35, 0xfe (front-face constant)
    a.vop1(0x01, 29, iconst(0), None); // v_mov_b32 v29, 0 (`flags`)
    a.vop1(0x01, 30, iconst(0), None); // v_mov_b32 v30, 0 (`cur_inst`)
    a.vop1(0x01, 31, iconst(0), None); // v_mov_b32 v31, 0 (`cur_tri`)
    a.vop1(0x01, 32, iconst(0), None); // v_mov_b32 v32, 0 (`user_acc` for callback)
    a.vop1(0x01, 13, vreg(2), None); // origin.x
    a.vop1(0x01, 14, vreg(3), None); // origin.y
    a.vop1(0x01, 15, vreg(4), None); // origin.z
    a.vop1(0x01, 16, vreg(5), None); // dir.x
    a.vop1(0x01, 17, vreg(6), None); // dir.y
    a.vop1(0x01, 18, vreg(7), None); // dir.z
    a.vop1(0x01, 19, iconst(0), None); // inv_dir.x (unused by lifted query)
    a.vop1(0x01, 33, iconst(0), None);
    a.vop1(0x01, 34, iconst(0), None);

    let hdr = a.pos();
    a.vop3(0x2FF, 10, 0, iconst(5), vreg(20), 0, 0); // v_lshlrev_b64 v[10:11], 5, v[20:21]
    a.vop3(0x30F, 10, 106, vreg(10), vreg(22), 0, 0); // v_add_co_u32 v10, vcc, v10, v22
    a.vop1(0x01, 12, vreg(23), None); // v12 = tmax
    a.bvh64(40, 10, 2); // image_bvh64_intersect_ray v[40:43], v[10:21], s[0:7]

    a.vop2(0x16, 44, iconst(3), 22, None); // v_lshrrev_b32 v44, 3, v22 (`cur_node`)
    a.vop3(0x0C2, 10, 0, iconst(6), vreg(44), 0, 0); // v_cmp_eq_u32 s[10:11], 6, v44
    a.vop3(0x101, 30, 0, vreg(30), vreg(22), 10, 0); // v_cndmask_b32 v30, v30, v22, s[10:11]
    a.vop3(0x101, 31, 0, vreg(22), vreg(31), 10, 0); // v_cndmask_b32 v31, v22, v31, s[10:11]
    a.global_load(0x0E, 46, 10, 0x7D, 0); // global_load_dwordx4 v[46:49], v[10:11], off
    a.vop3(0x101, 20, 0, vreg(20), vreg(47), 10, 0);
    a.vop3(0x101, 21, 0, vreg(21), vreg(48), 10, 0);
    a.vop1(0x01, 22, vreg(40), None);

    a.vop2(0x1B, 50, 0xFF, 46, Some(0xFF00_0000)); // v_and_b32 v50, 0xff000000, v46 (mask=0xFF)
    a.vop2(0x09, 51, iconst(0), 46, None); // v_mul_i32_i24 v51, 0, v46 (cull=NONE)
    a.vop3(0x371, 52, 0, vreg(51), iconst(3), iconst(0), 0); // v_and_or_b32 v52, v51, 3, 0 (opacity=NONE)
    a.vop2(0x1A, 53, iconst(2), 52, None); // v_lshlrev_b32 v53, 2, v52
    a.vop3(0x14A, 29, 0, iconst(60), vreg(53), vreg(29), 0); // v_bfi_b32 v29, 60, v53, v29

    a.vop1(0x2A, 54, vreg(41), None); // v_rcp_f32 v54, v41 (`inv_d`)
    a.vop2(0x08, 55, vreg(54), 40, None); // v_mul_f32 v55, v54, v40 (`v_t`)
    a.vop3(0x149, 56, 0, vreg(29), iconst(2), iconst(2), 0); // v_bfe_i32 v56, v29, 2, 2
    a.vop3(0x004, 12, 0, iconst(0), vreg(55), 0, 0); // v_cmp_gt_f32 s[12:13], 0, v55 (`tmin=Zero`)
    a.vop3(0x001, 14, 0, vreg(55), vreg(23), 0, 0); // v_cmp_lt_f32 s[14:15], v55, v23 (`tmax_in_tri`)
    a.vop2(0x08, 57, vreg(54), 42, None); // v_mul_f32 v57, v54, v42 (`cand_u`)
    a.vop2(0x08, 58, vreg(54), 43, None); // v_mul_f32 v58, v54, v43 (`cand_v`)
    a.vop3(0x001, 16, 0, iconst(0), vreg(54), 0, 0); // v_cmp_lt_f32 s[16:17], 0, v54
    a.vop3_lit(0x101, 59, 0, 0xFF, vreg(35), 16, 0xFF); // v_cndmask_b32 v59, 0xff, v35(0xfe), s[16:17]
    a.vop2(0x1D, 60, vreg(59), 56, None); // v_xor_b32 v60, v59, v56 (`cand_ff`)

    if with_callback {
        if wave64 {
            a.sop1(0x04, 18, 126, None); // s_mov_b64 s[18:19], exec
        } else {
            a.sop1(0x03, 18, 126, None); // s_mov_b32 s18, exec_lo
        }
        a.vop3(0x0D5, 126, 0, iconst(1), vreg(46), 0, 0);
        let skip_cb = a.sopp(0x08, 0); // s_cbranch_execz after_cb

        a.vop2(0x25, 32, iconst(1), 32, None); // v_add_nc_u32 v32, 1, v32
        a.vop3_lit(0x006, 20, 0, vreg(57), 0xFF, 0, 0.3f32.to_bits()); // v_cmp_ge_f32 s[20:21], v57, 0.3
        a.vop3(0x101, 23, 0, vreg(23), vreg(55), 20, 0); // v_cndmask_b32 v23, v23, v55, s[20:21]
        a.vop3(0x101, 24, 0, vreg(24), vreg(30), 20, 0);
        a.vop3(0x101, 25, 0, vreg(25), vreg(31), 20, 0);
        a.vop3(0x101, 26, 0, vreg(26), vreg(57), 20, 0);
        a.vop3(0x101, 27, 0, vreg(27), vreg(58), 20, 0);
        a.vop3(0x101, 28, 0, vreg(28), vreg(60), 20, 0);

        let after_cb = a.pos();
        a.patch_branch(skip_cb, after_cb);
        if wave64 {
            a.sop2(0x11, 126, 126, 18, None); // s_or_b64 exec, exec, s[18:19]
        } else {
            a.sop2(0x10, 126, 126, 18, None); // s_or_b32 exec_lo, exec_lo, s18
        }
    } else {
        a.vop1(0x01, 23, vreg(55), None); // tmax = v_t
        a.vop1(0x01, 24, vreg(30), None); // hit_inst = cur_inst
        a.vop1(0x01, 25, vreg(31), None); // hit_tri = cur_tri
        a.vop1(0x01, 26, vreg(57), None); // hit_u = cand_u
        a.vop1(0x01, 27, vreg(58), None); // hit_v = cand_v
        a.vop1(0x01, 28, vreg(60), None); // hit_ff = cand_ff
    }

    let latch = a.sopp(0x09, 0);
    a.patch_branch(latch, hdr);

    a.vop2(0x16, 62, iconst(3), 24, None); // v_lshrrev_b32 v62, 3, v24
    a.vop1(0x01, 63, iconst(0), None); // v63 = 0
    a.vop3(0x2FF, 62, 0, iconst(6), vreg(62), 0, 0); // v_lshlrev_b64 v[62:63], 6, v[62:63]
    a.vop3(0x30F, 64, 106, 8, vreg(62), 0, 0); // v_add_co_u32 v64, vcc, s8, v62
    a.vop1(0x01, 65, 9, None); // v65 = s9

    a.global_load(0x0C, 70, 64, 0x7D, 48); // InstanceId (SPIR-V 6019)
    a.global_load(0x0C, 71, 64, 0x7D, 52); // InstanceContribution (SPIR-V 6021)
    a.global_load(0x0C, 72, 64, 0x7D, 112); // InstanceIndex (SPIR-V 6020)
    a.global_load(0x0E, 76, 64, 0x7D, 0); // ObjToWorldRow(0)
    a.global_load(0x0E, 80, 64, 0x7D, 16); // ObjToWorldRow(1)
    a.global_load(0x0E, 84, 64, 0x7D, 32); // ObjToWorldRow(2)
    a.global_load(0x0C, 73, 64, 0x7D, 60); // blas_base (dead after lifting!)

    a.vop1(0x01, 74, iconst(0), None); // hi=0 for v[73:74]
    a.vop3(0x2FF, 66, 0, iconst(8), vreg(73), 0, 0); // v_lshlrev_b64 v[66:67], 8, v[73:74]
    a.vop2(0x16, 68, iconst(3), 25, None); // v_lshrrev_b32 v68, 3, v25
    a.vop1(0x01, 69, iconst(0), None);
    a.vop3(0x2FF, 68, 0, iconst(6), vreg(68), 0, 0); // v_lshlrev_b64 v[68:69], 6, v[68:69]
    a.vop3(0x30F, 68, 106, vreg(66), vreg(68), 0, 0); // tri_node_base lo
    a.vop1(0x01, 69, vreg(67), None);

    a.global_load(0x0C, 74, 68, 0x7D, 48); // GeometryIndexShl8
    a.global_load(0x0C, 75, 68, 0x7D, 52); // PrimitiveIndex

    a.vop2(0x0B, 100, iconst(12), 24, None); // v_mul_u32_u24 v100, 12, v24
    a.vop2(0x25, 101, vreg(68), 100, None); // tri_node_base + mul12
    a.vop1(0x01, 102, vreg(69), None);
    a.global_load(0x0F, 88, 101, 0x7D, 0); // v[88:90] = TriVertex(0)

    a.vop2(0x0B, 103, iconst(12), 25, None);
    a.vop2(0x25, 104, vreg(68), 103, None);
    a.vop1(0x01, 105, vreg(69), None);
    a.global_load(0x0F, 91, 104, 0x7D, 0); // v[91:93] = TriVertex(1)

    a.vop2(0x0B, 106, iconst(12), 26, None);
    a.vop2(0x25, 107, vreg(68), 106, None);
    a.vop1(0x01, 108, vreg(69), None);
    a.global_load(0x0F, 94, 107, 0x7D, 0); // v[94:96] = TriVertex(2)

    a.vop2(0x04, 97, vreg(91), 88, None); // v_sub_f32 v97, v91(v1.x), v88(v0.x)
    a.vop2(0x04, 98, vreg(94), 88, None); // v_sub_f32 v98, v94(v2.x), v88(v0.x)
    a.vop3(0x141, 99, 0, vreg(97), vreg(98), vreg(98), 4); // v_mad_f32 v99, v97, v98, -v98

    let store_regs: &[u32] = &[
        24, // [8]  hit_sentinel
        23, // [9]  committed_t
        26, // [10] committed_u
        27, // [11] committed_v
        28, // [12] committed_ff
        70, // [13] InstanceId (6019)
        71, // [14] InstanceContribution (6021)
        72, // [15] InstanceIndex (6020)
        76, 77, 78, 79, // [16..19] ObjToWorldRow(0)
        80, 81, 82, 83, // [20..23] ObjToWorldRow(1)
        84, 85, 86, 87, // [24..27] ObjToWorldRow(2)
        74, // [28] GeometryIndexShl8
        75, // [29] PrimitiveIndex
        88, 89, 90, // [30..32] TriVertex(0)
        91, 92, 93, // [33..35] TriVertex(1)
        94, 95, 96, // [36..38] TriVertex(2)
        32, // [39] callback accumulator
    ];
    for (idx, &vr) in store_regs.iter().enumerate() {
        a.global_store(0x1C, 1, vr, 0, 32 + (idx as u32) * 4);
    }
    a.sopp(0x01, 0); // s_endpgm
    a.bytes()
}

fn structures_compute_options() -> ShaderOptions {
    ShaderOptions {
        stage: crate::spirv::ShaderStage::Compute,
        wave64: false,
        vgprs: 112,
        user_sgpr_count: 6,
        workgroup_size: [32, 1, 1],
        target: Target {
            ray_nodes: RayNodes::Structures,
            ..Target::default()
        },
        ..ShaderOptions::default()
    }
}

#[test]
fn lifted_tlas_words_follow_the_descriptor_to_the_user_sgprs() {
    use crate::gfx10::samplers::resolve;
    use crate::spirv::{lifted_tlas_words, tlas_title_va};
    let code = build_synthetic_bvh64_shader(false, false);
    let words = lifted_tlas_words(&code, &structures_compute_options()).unwrap();
    assert_eq!(words.len(), 1, "one lifted query");
    let [d0, d1] = words[0].clone().expect("the descriptor is in user SGPRs s[2:3]");
    let start = |r: u8| match r {
        2 => Some(0x1234_56ff),
        3 => Some(0xabcd_0012),
        _ => None,
    };
    let [w0, w1] = resolve(&[d0, d1], start, |_| None).unwrap();
    assert_eq!(tlas_title_va(w0, w1), 0x0012_1234_5600);
    let native = ShaderOptions { target: Target::default(), ..structures_compute_options() };
    assert!(lifted_tlas_words(&code, &native).unwrap().is_empty());
}

#[test]
fn lifted_tlas_words_follow_the_descriptor_through_a_table_load() {
    use crate::gfx10::samplers::resolve;
    use crate::spirv::{lifted_tlas_words, tlas_title_va};
    let mut code: Vec<u8> = [0x3Du32 << 26 | 2 << 18 | 2 << 6, 0x7D << 25 | 0x40].iter().flat_map(|w| w.to_le_bytes()).collect();
    code.extend(build_synthetic_bvh64_shader(false, false));
    let words = lifted_tlas_words(&code, &structures_compute_options()).unwrap();
    assert_eq!(words.len(), 1, "one lifted query");
    let [d0, d1] = words[0].clone().expect("the descriptor is loaded from s[0:1] + 0x40");
    let start = |r: u8| match r {
        0 => Some(0x0000_8000),
        1 => Some(0x0000_0001),
        _ => None,
    };
    let read = |at: u64| match at {
        0x1_0000_8040 => Some(0x0bad_f000),
        0x1_0000_8044 => Some(0x0010_0042),
        _ => None,
    };
    let [w0, w1] = resolve(&[d0, d1], start, read).unwrap();
    assert_eq!(tlas_title_va(w0, w1), 0x0042_0bad_f000);
}

fn bvh32_base_after_shifts(two_tlases: bool) -> (SsaProg, Value, Value, usize, usize) {
    let mut a = Gfx10Asm::new();
    let mut to_join = None;
    let skip = two_tlases.then(|| a.sopp(0x08, 0)); // s_cbranch_execz other
    let first = a.pos() * 4;
    a.sop2(0x21, 6, 2, iconst(8), None); // s_lshr_b64 s[6:7], s[2:3], 8
    if let Some(skip) = skip {
        to_join = Some(a.sopp(0x02, 0)); // s_branch join
        let other = a.pos();
        a.patch_branch(skip, other);
        a.sop2(0x21, 6, 10, iconst(8), None); // other: s_lshr_b64 s[6:7], s[10:11], 8
    }
    let join = a.pos();
    if let Some(to_join) = to_join {
        a.patch_branch(to_join, join);
    }
    a.sop1(0x03, 12, iconst(0), None); // join: s_mov_b32 s12, 0
    let hdr = a.pos();
    a.vop1(0x01, 1, 6, None); // hdr: v_mov_b32 v1, s6
    a.vop1(0x01, 2, 7, None); // v_mov_b32 v2, s7
    let latch = a.sopp(0x09, 0); // s_cbranch_execnz hdr
    a.patch_branch(latch, hdr);
    a.sopp(0x01, 0); // s_endpgm
    let cfg = Cfg::build(&a.bytes(), false, 8).unwrap();
    let ir = SsaProg::build(&cfg, false);
    let (block, lo, hi) = ir
        .blocks
        .iter()
        .enumerate()
        .find_map(|(b, blk)| {
            let lo = blk.insts.iter().find(|i| i.name() == "v_mov_b32" && i.write(Reg::V(1)).is_some())?.read(Reg::S(6))?;
            let hi = blk.insts.iter().find(|i| i.name() == "v_mov_b32" && i.write(Reg::V(2)).is_some())?.read(Reg::S(7))?;
            Some((b, lo, hi))
        })
        .expect("the loop reads s[6:7]");
    (ir, lo, hi, block, first)
}

#[test]
fn a_bvh32_descriptor_merged_from_two_shifts_is_not_resolved() {
    let (ir, lo, hi, block, first) = bvh32_base_after_shifts(false);
    let (info, _) = detect::trace_tlas_source_bvh32(&ir, lo, hi, lo, block, &HashSet::from([block])).unwrap();
    assert_eq!(info.desc_at, Some((first, 2)));
    let (ir, lo, hi, block, _) = bvh32_base_after_shifts(true);
    let (info, _) = detect::trace_tlas_source_bvh32(&ir, lo, hi, lo, block, &HashSet::from([block])).unwrap();
    assert_eq!(info.desc_at, None);
}

/// The third walk of CS_RTDistantLODLightShadow: the descriptor's second word is a constant made in the loop,
/// and the title has reused the register of the shift's high word before the loop.
#[test]
fn a_bvh32_constant_second_word_does_not_read_the_shifts_high_register() {
    let mut a = Gfx10Asm::new();
    a.sop2(0x21, 6, 2, iconst(8), None); // s_lshr_b64 s[6:7], s[2:3], 8
    a.sop1(0x03, 7, 11, None); // s_mov_b32 s7, s11
    let hdr = a.pos();
    a.vop1(0x01, 1, 6, None); // hdr: v_mov_b32 v1, s6
    a.sop1(0x0b, 9, iconst(1), None); // s_brev_b32 s9, 1
    a.vop1(0x01, 2, 9, None); // v_mov_b32 v2, s9
    let latch = a.sopp(0x09, 0); // s_cbranch_execnz hdr
    a.patch_branch(latch, hdr);
    a.sopp(0x01, 0); // s_endpgm
    let cfg = Cfg::build(&a.bytes(), false, 8).unwrap();
    let ir = SsaProg::build(&cfg, false);
    let (block, lo, hi) = ir
        .blocks
        .iter()
        .enumerate()
        .find_map(|(b, blk)| {
            let lo = blk.insts.iter().find(|i| i.name() == "v_mov_b32" && i.write(Reg::V(1)).is_some())?.read(Reg::S(6))?;
            let hi = blk.insts.iter().find(|i| i.name() == "v_mov_b32" && i.write(Reg::V(2)).is_some())?.read(Reg::S(9))?;
            Some((b, lo, hi))
        })
        .expect("the loop reads s6 and s9");
    assert_eq!(ir.const_val(hi), Some(0x8000_0000));
    let (info, _) = detect::trace_tlas_source_bvh32(&ir, lo, hi, lo, block, &HashSet::from([block])).unwrap();
    assert!(info.base_lo_val.is_some());
    assert_eq!(info.base_hi_val, None);

    // a second word that is the shift's own high word still names it
    let (ir, lo, hi, block, _) = bvh32_base_after_shifts(false);
    let (info, _) = detect::trace_tlas_source_bvh32(&ir, lo, hi, lo, block, &HashSet::from([block])).unwrap();
    assert!(info.base_hi_val.is_some());
}

fn root_param(root: crate::native::RootType, user_data: u8, sgprs: u32) -> crate::native::RootParam {
    crate::native::RootParam { root, table_offset_dwords: 0, sgprs, base_register: 0, user_data, slot: user_data + 1 }
}

fn view_in_a_table_at(offset: u32) -> Vec<u8> {
    let mut a = Gfx10Asm::new();
    a.sop1(0x03, 1, iconst(0), None);
    a.push(0x3D << 26 | 2 << 18 | 2 << 6);
    a.push(0x7D << 25 | offset);
    let mut code = a.bytes();
    code.extend(build_synthetic_bvh64_shader(false, false));
    code
}

#[test]
fn a_view_in_a_table_traces_to_its_place() {
    use crate::native::RootType;
    use crate::spirv::{TlasView, Untraced, lifted_tlas_views};
    let opts = structures_compute_options();
    let table = [root_param(RootType::Table, 0, 1)];
    let views = lifted_tlas_views(&view_in_a_table_at(0x40), &opts, &table).unwrap();
    assert_eq!(views, [Ok(TlasView::Table { root_parameter: 1, dword: 0x10 })]);
    let views = lifted_tlas_views(&view_in_a_table_at(0x44), &opts, &table).unwrap();
    assert_eq!(views, [Err(Untraced::Misplaced { offset: 0x44 })]);
    let descriptor = [root_param(RootType::Descriptor, 0, 2)];
    let views = lifted_tlas_views(&view_in_a_table_at(0x40), &opts, &descriptor).unwrap();
    assert_eq!(views, [Err(Untraced::Root { sgpr: 0, root: Some(RootType::Descriptor) })]);
}

#[test]
fn a_view_at_a_run_time_heap_index_traces_to_the_heap() {
    use crate::native::RootType;
    use crate::spirv::{IndexSource, TlasView, lifted_tlas_views, lifted_tlas_words};
    let program = |per_lane: bool| {
        let mut a = Gfx10Asm::new();
        if per_lane {
            a.vop1(0x02, 8, vreg(0), None); // v_readfirstlane_b32 s8, v0
        }
        a.sop2(0x1E, 9, 8, iconst(5), None); // s_lshl_b32 s9, s8, 5
        a.sop1(0x03, 7, iconst(0), None); // s_mov_b32 s7, 0
        a.push(0x3D << 26 | 2 << 18 | 2 << 6 | 3); // s_load_dwordx4 s[2:5], s[6:7], s9
        a.push(9 << 25);
        a.sop2(0x0E, 3, 3, 0xFF, Some(0xFFFF)); // s_and_b32 s3, s3, 0xffff
        let mut code = a.bytes();
        code.extend(build_synthetic_bvh64_shader(false, false));
        code
    };
    let opts = structures_compute_options();
    let code = program(true);
    let words = lifted_tlas_words(&code, &opts).unwrap();
    assert_eq!(words.len(), 1, "one lifted query");
    assert!(words[0].is_err(), "{:?}", words[0]);
    let layout = [root_param(RootType::ResourceHeap, 6, 1), root_param(RootType::Constants, 8, 1)];
    assert_eq!(
        lifted_tlas_views(&code, &opts, &layout).unwrap(),
        [Ok(TlasView::Heap { root_parameter: 7, index: IndexSource::PerLane })]
    );
    assert_eq!(
        lifted_tlas_views(&program(false), &opts, &layout).unwrap(),
        [Ok(TlasView::Heap { root_parameter: 7, index: IndexSource::RootConstant { root_parameter: 9, dword: 0 } })]
    );
}

#[test]
fn a_view_in_user_sgprs_is_untraced() {
    use crate::native::RootType;
    use crate::spirv::{Untraced, lifted_tlas_views};
    let code = build_synthetic_bvh64_shader(false, false);
    let layout = [root_param(RootType::Descriptor, 2, 2)];
    let views = lifted_tlas_views(&code, &structures_compute_options(), &layout).unwrap();
    assert_eq!(views, [Err(Untraced::NoViewLoad)]);
}

#[test]
fn synthetic_bvh64_opaque_lifts_all_attr_landmines_and_respects_flags() {
    let code = build_synthetic_bvh64_shader(false, false);
    let mut cfg = Cfg::build(&code, false, 8).unwrap();
    let plan = analyze(&cfg, false);
    assert_eq!(plan.query_count(), 1, "expected 1 lifted BVH64 query");
    assert!(!plan.has_any_callback());
    plan.apply_to_cfg(&mut cfg, false);

    let mut opts = structures_compute_options();
    let compiled = translate_gfx10_to_spirv(&code, &opts).expect("translate lifted opaque bvh64");
    assert!(
        !compiled.uses_bvh64,
        "lifted query must not emit software bvh64 fallback"
    );
    let ops = spirv_opcodes(&compiled.words);
    for (name, op) in [
        ("OpConvertUToAccelerationStructureKHR", OP_CONVERT_U_TO_ACCELERATION_STRUCTURE_KHR),
        ("OpRayQueryInitializeKHR", OP_RAY_QUERY_INITIALIZE_KHR),
        ("OpRayQueryProceedKHR", OP_RAY_QUERY_PROCEED_KHR),
        ("OpRayQueryGetIntersectionTypeKHR", OP_RAY_QUERY_GET_INTERSECTION_TYPE_KHR),
        ("OpRayQueryGetIntersectionTKHR", OP_RAY_QUERY_GET_INTERSECTION_T_KHR),
        ("OpRayQueryGetIntersectionBarycentricsKHR", OP_RAY_QUERY_GET_INTERSECTION_BARYCENTRICS_KHR),
        ("OpRayQueryGetIntersectionFrontFaceKHR", OP_RAY_QUERY_GET_INTERSECTION_FRONT_FACE_KHR),
        ("OpRayQueryGetIntersectionInstanceCustomIndexKHR (6019)", OP_RAY_QUERY_GET_INTERSECTION_INSTANCE_CUSTOM_INDEX_KHR),
        ("OpRayQueryGetIntersectionInstanceIdKHR (6020)", OP_RAY_QUERY_GET_INTERSECTION_INSTANCE_ID_KHR),
        ("OpRayQueryGetIntersectionInstanceShaderBindingTableRecordOffsetKHR (6021)", OP_RAY_QUERY_GET_INTERSECTION_INSTANCE_SBT_OFFSET_KHR),
        ("OpRayQueryGetIntersectionGeometryIndexKHR", OP_RAY_QUERY_GET_INTERSECTION_GEOMETRY_INDEX_KHR),
        ("OpRayQueryGetIntersectionPrimitiveIndexKHR", OP_RAY_QUERY_GET_INTERSECTION_PRIMITIVE_INDEX_KHR),
        ("OpRayQueryGetIntersectionObjectToWorldKHR", OP_RAY_QUERY_GET_INTERSECTION_OBJECT_TO_WORLD_KHR),
        ("OpRayQueryGetIntersectionTriangleVertexPositionsKHR", OP_RAY_QUERY_GET_INTERSECTION_TRIANGLE_VERTEX_POSITIONS_KHR),
    ] {
        assert!(ops.contains(&op), "expected {name} ({op}) in lifted SPIR-V");
    }
    let pos_fetch_count = ops
        .iter()
        .filter(|&&op| op == OP_RAY_QUERY_GET_INTERSECTION_TRIANGLE_VERTEX_POSITIONS_KHR)
        .count();
    assert_eq!(
        pos_fetch_count, 3,
        "all 3 vertices (v0, v1, v2) must use PositionFetch with no TriVertex(0) short-circuit"
    );
    spirv_val(&compiled.words).expect("lifted opaque bvh64 must pass spirv-val");

    opts.target.ray_nodes = RayNodes::Native;
    let native = translate_gfx10_to_spirv(&code, &opts).expect("translate native bvh64");
    assert!(native.uses_bvh64, "RayNodes::Native must keep native bvh64 path");
    assert!(
        !spirv_opcodes(&native.words).contains(&OP_RAY_QUERY_INITIALIZE_KHR),
        "RayNodes::Native must not emit RayQueryKHR"
    );
}

#[test]
fn synthetic_bvh64_callback_wave_lockstep_wave32_and_wave64() {
    for wave64 in [false, true] {
        let code = build_synthetic_bvh64_shader(true, wave64);
        let cfg = Cfg::build(&code, wave64, 8).unwrap();
        let plan = analyze(&cfg, wave64);
        assert_eq!(plan.query_count(), 1, "wave64={wave64}: expected 1 lifted callback query");
        assert!(plan.has_any_callback(), "wave64={wave64}: expected callback detected");

        let opts = ShaderOptions {
            wave64,
            workgroup_size: [if wave64 { 64 } else { 32 }, 1, 1],
            ..structures_compute_options()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts)
            .unwrap_or_else(|e| panic!("wave64={wave64}: translate failed: {e}"));
        assert!(!compiled.uses_bvh64);
        let ops = spirv_opcodes(&compiled.words);
        assert!(ops.contains(&OP_RAY_QUERY_INITIALIZE_KHR));
        assert!(ops.contains(&OP_RAY_QUERY_PROCEED_KHR));
        assert!(ops.contains(&OP_RAY_QUERY_CONFIRM_INTERSECTION_KHR));
        assert!(
            ops.contains(&OP_GROUP_NON_UNIFORM_BALLOT),
            "wave64={wave64}: wave-lockstep Proceed() loop must use subgroup ballot"
        );
        spirv_val(&compiled.words)
            .unwrap_or_else(|e| panic!("wave64={wave64}: spirv-val failed: {e}"));
    }
}

fn build_synthetic_bvh64_callback_cand_attrs_shader(wave64: bool) -> Vec<u8> {
    let mut a = Gfx10Asm::new();
    let vreg = |v: u32| 256 + v;
    let iconst = |k: u32| 128 + k;

    a.sop2(0x21, 6, 2, iconst(8), None);
    a.sop2(0x0E, 8, 2, 0xFF, Some(0xFFFF_FF00));
    a.sop2(0x0E, 9, 3, 0xFF, Some(0x0000_FFFF));

    a.vop2(0x1A, 1, iconst(8), 0, None);
    a.global_load(0x0E, 2, 1, 0, 0);
    a.global_load(0x0E, 6, 1, 0, 16);

    a.vop1(0x01, 20, 6, None);
    a.vop1(0x01, 21, 7, None);
    a.vop1(0x01, 22, iconst(1), None);
    a.vop1(0x01, 23, vreg(8), None);
    a.vop1(0x01, 24, iconst(0), None);
    a.vop1(0x01, 25, iconst(0), None);
    a.vop1(0x01, 26, iconst(0), None);
    a.vop1(0x01, 27, iconst(0), None);
    a.vop1(0x01, 28, iconst(0), None);
    a.vop1(0x01, 29, iconst(0), None);
    a.vop1(0x01, 30, iconst(0), None);
    a.vop1(0x01, 31, iconst(0), None);
    a.vop1(0x01, 32, iconst(0), None);
    a.vop1(0x01, 35, 0xFF, Some(0xFE));

    a.vop1(0x01, 13, vreg(2), None);
    a.vop1(0x01, 14, vreg(3), None);
    a.vop1(0x01, 15, vreg(4), None);
    a.vop1(0x01, 16, vreg(5), None);
    a.vop1(0x01, 17, vreg(6), None);
    a.vop1(0x01, 18, vreg(7), None);
    a.vop1(0x01, 19, iconst(0), None);
    a.vop1(0x01, 33, iconst(0), None);
    a.vop1(0x01, 34, iconst(0), None);

    let hdr = a.pos();
    a.vop3(0x2FF, 10, 0, iconst(5), vreg(20), 0, 0);
    a.vop3(0x30F, 10, 106, vreg(10), vreg(22), 0, 0);
    a.vop1(0x01, 12, vreg(23), None);
    a.bvh64(40, 10, 2);

    a.vop2(0x16, 44, iconst(3), 22, None);
    a.vop3(0x0C2, 10, 0, iconst(6), vreg(44), 0, 0);
    a.vop3(0x101, 30, 0, vreg(30), vreg(22), 10, 0);
    a.vop3(0x101, 31, 0, vreg(22), vreg(31), 10, 0);
    a.global_load(0x0E, 46, 10, 0x7D, 0);
    a.vop3(0x101, 20, 0, vreg(20), vreg(47), 10, 0);
    a.vop3(0x101, 21, 0, vreg(21), vreg(48), 10, 0);
    a.vop1(0x01, 22, vreg(40), None);

    a.vop2(0x1B, 50, 0xFF, 46, Some(0xFF00_0000));
    a.vop2(0x09, 51, iconst(0), 46, None);
    a.vop3(0x371, 52, 0, vreg(51), iconst(3), iconst(0), 0);
    a.vop2(0x1A, 53, iconst(2), 52, None);
    a.vop3(0x14A, 29, 0, iconst(60), vreg(53), vreg(29), 0);

    a.vop1(0x2A, 54, vreg(41), None);
    a.vop2(0x08, 55, vreg(54), 40, None);
    a.vop3(0x149, 56, 0, vreg(29), iconst(2), iconst(2), 0);
    a.vop3(0x004, 12, 0, iconst(0), vreg(55), 0, 0);
    a.vop3(0x001, 14, 0, vreg(55), vreg(23), 0, 0);
    a.vop2(0x08, 57, vreg(54), 42, None);
    a.vop2(0x08, 58, vreg(54), 43, None);
    a.vop3(0x001, 16, 0, iconst(0), vreg(54), 0, 0);
    a.vop3_lit(0x101, 59, 0, 0xFF, vreg(35), 16, 0xFF);
    a.vop2(0x1D, 60, vreg(59), 56, None);

    if wave64 {
        a.sop1(0x04, 18, 126, None);
    } else {
        a.sop1(0x03, 18, 126, None);
    }
    a.vop3(0x0D5, 126, 0, iconst(1), vreg(46), 0, 0);
    let skip_cb = a.sopp(0x08, 0);

    a.vop2(0x16, 80, iconst(3), 30, None);
    a.vop1(0x01, 81, iconst(0), None);
    a.vop3(0x2FF, 80, 0, iconst(6), vreg(80), 0, 0);
    a.vop3(0x30F, 82, 106, 8, vreg(80), 0, 0);
    a.vop1(0x01, 83, 9, None);
    a.global_load(0x0C, 84, 82, 0x7D, 48); // Candidate InstanceId
    a.global_load(0x0C, 85, 82, 0x7D, 60); // DEAD BLAS pointer fetch inside callback!

    a.vop1(0x01, 86, iconst(0), None);
    a.vop3(0x2FF, 87, 0, iconst(8), vreg(85), 0, 0);
    a.vop2(0x16, 89, iconst(3), 31, None);
    a.vop1(0x01, 90, iconst(0), None);
    a.vop3(0x2FF, 89, 0, iconst(6), vreg(89), 0, 0);
    a.vop3(0x30F, 89, 106, vreg(87), vreg(89), 0, 0);
    a.vop1(0x01, 90, vreg(88), None);
    a.global_load(0x0C, 91, 89, 0x7D, 48); // Candidate GeometryIndexShl8
    a.global_load(0x0C, 92, 89, 0x7D, 52); // Candidate PrimitiveIndex

    a.vop2(0x1B, 93, iconst(15), 84, None);
    a.vop2(0x16, 94, iconst(8), 91, None);
    a.vop2(0x25, 93, vreg(93), 94, None);
    a.vop2(0x25, 93, vreg(93), 92, None);
    a.vop2(0x25, 93, iconst(1), 93, None);
    a.vop2(0x25, 32, vreg(32), 93, None);

    a.vop3(0x0C2, 20, 0, iconst(1), vreg(92), 0, 0);
    a.vop3(0x101, 23, 0, vreg(23), vreg(55), 20, 0);
    a.vop3(0x101, 24, 0, vreg(24), vreg(30), 20, 0);
    a.vop3(0x101, 25, 0, vreg(25), vreg(31), 20, 0);
    a.vop3(0x101, 26, 0, vreg(26), vreg(57), 20, 0);
    a.vop3(0x101, 27, 0, vreg(27), vreg(58), 20, 0);
    a.vop3(0x101, 28, 0, vreg(28), vreg(60), 20, 0);

    let after_cb = a.pos();
    a.patch_branch(skip_cb, after_cb);
    if wave64 {
        a.sop2(0x11, 126, 126, 18, None);
    } else {
        a.sop2(0x10, 126, 126, 18, None);
    }

    let latch = a.sopp(0x09, 0);
    a.patch_branch(latch, hdr);

    a.global_store(0x1C, 1, 24, 0, 32);
    a.global_store(0x1C, 1, 23, 0, 36);
    a.global_store(0x1C, 1, 32, 0, 40);
    a.sopp(0x01, 0);
    a.bytes()
}

#[test]
fn callback_dead_sites_stubbed_and_cand_getters_guard_without_type_recheck() {
    for wave64 in [false, true] {
        let code = build_synthetic_bvh64_callback_cand_attrs_shader(wave64);
        let cfg = Cfg::build(&code, wave64, 100).unwrap();
        let plan = analyze(&cfg, wave64);
        assert_eq!(plan.query_count(), 1);
        assert!(!plan.dead_sites.is_empty(), "expected dead BLAS pointer load in callback");
        let cb = plan.query_list[0].callback.as_ref().expect("expected callback");
        match &cb.body {
            CallbackBody::Inline { orig_block, insts } => {
                for ins in insts {
                    if plan.dead_sites.contains_key(&(*orig_block, ins.offset)) {
                        assert_eq!(
                            ins.name(),
                            Some("v_mov_b32"),
                            "wave64={wave64}: dead callback load must be stubbed to v_mov_b32, got {:?}",
                            ins.name()
                        );
                    }
                }
            }
            CallbackBody::Blocks { sub_cfg } => {
                for (sb, blk) in sub_cfg.cfg.blocks.iter().enumerate() {
                    let orig_b = sub_cfg.orig_block_ids[sb];
                    for ins in &blk.insts {
                        if plan.dead_sites.contains_key(&(orig_b, ins.offset)) {
                            assert_eq!(
                                ins.name(),
                                Some("v_mov_b32"),
                                "wave64={wave64}: dead callback load must be stubbed to v_mov_b32"
                            );
                        }
                    }
                }
            }
        }

        let opts = ShaderOptions {
            wave64,
            vgprs: 100,
            workgroup_size: [if wave64 { 64 } else { 32 }, 1, 1],
            ..structures_compute_options()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).expect("translate cand-attr callback");
        let ops = spirv_opcodes(&compiled.words);
        assert!(ops.contains(&OP_RAY_QUERY_GET_INTERSECTION_INSTANCE_CUSTOM_INDEX_KHR));
        assert!(ops.contains(&OP_RAY_QUERY_GET_INTERSECTION_GEOMETRY_INDEX_KHR));
        assert!(ops.contains(&OP_RAY_QUERY_GET_INTERSECTION_PRIMITIVE_INDEX_KHR));
        let get_type_count = ops
            .iter()
            .filter(|&&op| op == OP_RAY_QUERY_GET_INTERSECTION_TYPE_KHR)
            .count();
        assert_eq!(
            get_type_count, 3,
            "wave64={wave64}: candidate attr getters must guard on cand_is_tri_var, not re-call GetIntersectionType(Candidate)"
        );
        spirv_val(&compiled.words).expect("cand-attr callback must pass spirv-val");
    }
}

#[test]
fn dyn_ray_flags_strips_primitive_culling_and_conflicting_bits() {
    let mut a = Gfx10Asm::new();
    let vreg = |v: u32| 256 + v;
    let iconst = |k: u32| 128 + k;

    a.sop2(0x21, 6, 2, iconst(8), None);
    a.sop2(0x0E, 8, 2, 0xFF, Some(0xFFFF_FF00));
    a.sop2(0x0E, 9, 3, 0xFF, Some(0x0000_FFFF));

    a.vop2(0x1A, 1, iconst(8), 0, None);
    a.global_load(0x0E, 2, 1, 0, 0);
    a.global_load(0x0E, 6, 1, 0, 16);
    a.global_load(0x0C, 36, 1, 0, 32); // dynamic RayFlags register `v36`

    a.vop1(0x01, 20, 6, None);
    a.vop1(0x01, 21, 7, None);
    a.vop1(0x01, 22, iconst(1), None);
    a.vop1(0x01, 23, vreg(8), None);
    a.vop1(0x01, 24, iconst(0), None);
    a.vop1(0x01, 29, iconst(0), None);
    a.vop1(0x01, 30, iconst(0), None);
    a.vop1(0x01, 31, iconst(0), None);
    a.vop1(0x01, 35, 0xFF, Some(0xFE));

    a.vop1(0x01, 13, vreg(2), None);
    a.vop1(0x01, 14, vreg(3), None);
    a.vop1(0x01, 15, vreg(4), None);
    a.vop1(0x01, 16, vreg(5), None);
    a.vop1(0x01, 17, vreg(6), None);
    a.vop1(0x01, 18, vreg(7), None);
    a.vop1(0x01, 19, iconst(0), None);

    let hdr = a.pos();
    a.vop3(0x2FF, 10, 0, iconst(5), vreg(20), 0, 0);
    a.vop3(0x30F, 10, 106, vreg(10), vreg(22), 0, 0);
    a.vop1(0x01, 12, vreg(23), None);
    a.bvh64(40, 10, 2);

    a.vop2(0x16, 44, iconst(3), 22, None);
    a.vop3(0x0C2, 10, 0, iconst(6), vreg(44), 0, 0);
    a.vop3(0x101, 30, 0, vreg(30), vreg(22), 10, 0);
    a.vop3(0x101, 31, 0, vreg(22), vreg(31), 10, 0);
    a.global_load(0x0E, 46, 10, 0x7D, 0);
    a.vop3(0x101, 20, 0, vreg(20), vreg(47), 10, 0);
    a.vop3(0x101, 21, 0, vreg(21), vreg(48), 10, 0);
    a.vop1(0x01, 22, vreg(40), None);

    a.vop2(0x1B, 50, 0xFF, 46, Some(0xFF00_0000));
    a.vop3(0x149, 61, 0, vreg(36), iconst(4), iconst(2), 0); // v_bfe_i32 v61, v36, 4, 2
    a.vop2(0x12, 62, 193, 61, None); // v_max_i32 v62, -1, v61 (193 = inline -1)
    a.vop2(0x09, 51, vreg(62), 46, None); // v_mul_i32_i24 v51, v62, v46
    a.vop3(0x371, 52, 0, vreg(51), iconst(3), iconst(4), 0); // v_and_or_b32 v52, v51, 3, 4 (FORCE_OPAQUE=0x01)
    a.vop2(0x1A, 53, iconst(2), 52, None);
    a.vop3(0x14A, 29, 0, iconst(60), vreg(53), vreg(29), 0);

    a.vop1(0x2A, 54, vreg(41), None);
    a.vop2(0x08, 55, vreg(54), 40, None);
    a.vop3(0x149, 56, 0, vreg(29), iconst(2), iconst(2), 0);
    a.vop3(0x004, 12, 0, iconst(0), vreg(55), 0, 0);
    a.vop3(0x001, 14, 0, vreg(55), vreg(23), 0, 0);
    a.vop1(0x01, 23, vreg(55), None);
    a.vop1(0x01, 24, vreg(30), None);
    let latch = a.sopp(0x09, 0);
    a.patch_branch(latch, hdr);
    a.global_store(0x1C, 1, 24, 0, 36);
    a.global_store(0x1C, 1, 23, 0, 40);
    a.sopp(0x01, 0);

    let code = a.bytes();
    let cfg = Cfg::build(&code, false, 72).unwrap();
    let plan = analyze(&cfg, false);
    assert_eq!(plan.query_count(), 1);
    assert_eq!(plan.query_list[0].dyn_ray_flags, Some(Reg::V(36)));
    assert_eq!(plan.query_list[0].const_ray_flags, ray_flag::FORCE_OPAQUE);

    let opts = ShaderOptions { vgprs: 72, ..structures_compute_options() };
    let compiled = translate_gfx10_to_spirv(&code, &opts).expect("translate dyn_ray_flags");
    let consts: Vec<_> = spirv_ops(&compiled.words)
        .filter(|(op, a)| *op == OP_CONSTANT && a.len() == 3)
        .map(|(_, a)| a[2])
        .collect();
    assert!(
        consts.contains(&0xF5),
        "expected dyn_ray_flags mask 0xF5 (strips 0x08/0x100/0x200 and conflicting FORCE_NON_OPAQUE=0x02)"
    );
    assert!(
        !consts.contains(&0x1FF),
        "must not emit 0x1FF mask allowing unenabled SkipTrianglesKHR (0x100)"
    );
    spirv_val(&compiled.words).expect("dyn_ray_flags shader must pass spirv-val");
}

#[test]
fn non_rt_shader_keeps_identical_spirv_under_structures() {
    let mut a = Gfx10Asm::new();
    a.global_store(0x1C, 0, 1, 0, 0);
    a.sopp(0x01, 0);
    let code = a.bytes();

    let mut opts = ShaderOptions {
        stage: crate::spirv::ShaderStage::Compute,
        wave64: false,
        vgprs: 8,
        user_sgpr_count: 4,
        workgroup_size: [32, 1, 1],
        target: Target {
            ray_nodes: RayNodes::Native,
            ..Target::default()
        },
        ..ShaderOptions::default()
    };
    let native = translate_gfx10_to_spirv(&code, &opts).expect("translate RayNodes::Native");
    opts.target.ray_nodes = RayNodes::Structures;
    let structures = translate_gfx10_to_spirv(&code, &opts).expect("translate RayNodes::Structures");
    assert_eq!(
        native.words, structures.words,
        "non-RT shader SPIR-V must remain bit-identical under RayNodes::Structures"
    );
    spirv_val(&structures.words).expect("non-RT shader must pass spirv-val");
}

#[test]
fn fspx_shipped_bvh64_idioms_lift_and_validate() {
    let mut a = Gfx10Asm::new();

    a.sop2(0x21, 6, 2, iconst(8), None); // s_lshr_b64 s[6:7], s[2:3], 8
    a.sop2(0x25, 10, iconst(40), iconst(8), None); // s_bfm_b64 s[10:11], 40, 8 (mask ~0xff)
    a.sop2(0x0F, 12, 2, 10, None); // s_and_b64 s[12:13], s[2:3], s[10:11]
    a.sop1(0x04, 8, 12, None); // s_mov_b64 s[8:9], s[12:13]

    a.vop2(0x1A, 1, iconst(8), 0, None);
    a.global_load(0x0E, 2, 1, 0, 0);
    a.global_load(0x0E, 6, 1, 0, 16);

    a.vop1(0x01, 20, 6, None);
    a.vop1(0x01, 21, 7, None);
    a.vop1(0x01, 22, iconst(1), None);
    a.vop1(0x01, 23, vreg(8), None);
    a.vop1(0x01, 24, iconst(0), None); // hit_tri
    a.vop1(0x01, 25, iconst(0), None); // hit_inst
    a.vop1(0x01, 26, iconst(0), None); // hit_u
    a.vop1(0x01, 27, iconst(0), None); // hit_v
    a.vop1(0x01, 29, iconst(0), None); // flags
    a.vop1(0x01, 30, iconst(0), None); // cur_tri
    a.vop1(0x01, 31, iconst(0), None); // cur_inst

    a.vop1(0x01, 13, vreg(2), None);
    a.vop1(0x01, 14, vreg(3), None);
    a.vop1(0x01, 15, vreg(4), None);
    a.vop1(0x01, 16, vreg(5), None);
    a.vop1(0x01, 17, vreg(6), None);
    a.vop1(0x01, 18, vreg(7), None);
    a.vop1(0x01, 19, iconst(0), None);

    let hdr = a.pos();
    a.vop3(0x2FF, 10, 0, iconst(5), vreg(20), 0, 0);
    a.vop3(0x30F, 10, 106, vreg(10), vreg(22), 0, 0);
    a.vop1(0x01, 12, vreg(23), None);
    a.bvh64(40, 10, 2);

    a.vop2(0x16, 44, iconst(3), 22, None);
    a.vop3(0x082, 10, 0, iconst(6), vreg(44), 0, 0); // v_cmp_eq_i32 s10, 6, v44
    a.vop3(0x101, 30, 0, vreg(30), vreg(22), 10, 0);
    a.vop3(0x101, 31, 0, vreg(22), vreg(31), 10, 0);
    a.global_load(0x0E, 60, 10, 0x7D, 76);
    a.global_load(0x0E, 64, 10, 0x7D, 92);
    a.global_load(0x0E, 46, 10, 0x7D, 0);
    a.vop3(0x101, 20, 0, vreg(20), vreg(47), 10, 0);
    a.vop3(0x101, 21, 0, vreg(21), vreg(48), 10, 0);
    a.vop1(0x01, 22, vreg(40), None);

    a.vop2(0x1B, 50, 0xFF, 46, Some(0xFF00_0000));
    a.vop3(0x14A, 29, 0, iconst(60), iconst(44), vreg(29), 0);

    a.vop1(0x2A, 54, vreg(41), None);
    a.vop2(0x08, 55, vreg(54), 40, None);
    a.vop2(0x08, 48, vreg(54), 42, None); // cand_u = inv_d * u_num
    a.vop2(0x08, 49, vreg(54), 43, None); // cand_v = inv_d * v_num
    a.vop3(0x149, 56, 0, vreg(29), iconst(2), iconst(2), 0);
    a.vop3(0x004, 12, 0, iconst(0), vreg(55), 0, 0);
    a.vop3(0x001, 14, 0, vreg(55), vreg(23), 0, 0);
    a.vop1(0x01, 23, vreg(55), None);
    a.vop1(0x01, 24, vreg(30), None);
    a.vop1(0x01, 25, vreg(31), None);
    a.vop3(0x300, 26, 0, iconst(0), vreg(48), 0, 0); // v_lshrrev_b64 v[26:27], 0, v[48:49]
    let latch = a.sopp(0x09, 0);
    a.patch_branch(latch, hdr);

    a.vop2(0x16, 56, iconst(3), 24, None); // v_lshrrev_b32 v56, 3, v24 (hit_inst >> 3)
    a.vop1(0x01, 57, iconst(0), None);
    a.vop3(0x2FF, 56, 0, iconst(6), vreg(56), 0, 0); // v_lshlrev_b64 v[56:57], 6, v[56:57]
    a.vop3(0x30F, 56, 106, 8, vreg(56), 0, 0); // v_add_co_u32 v56, vcc, s8, v56
    a.vop1(0x01, 57, 9, None); // v_mov_b32 v57, s9
    a.global_load(0x0F, 58, 56, 0x7D, 0); // global_load_dwordx3 v[58:60], v[56:57], off

    a.global_store(0x1C, 1, 23, 0, 32);
    a.global_store(0x1C, 1, 26, 0, 36);
    a.global_store(0x1C, 1, 27, 0, 40);
    a.global_store(0x1C, 1, 58, 0, 44);
    a.sopp(0x01, 0);

    let code = a.bytes();
    let cfg = Cfg::build(&code, false, 72).unwrap();
    let plan = analyze(&cfg, false);
    assert_eq!(plan.query_count(), 1, "expected FSPX bvh64 query to lift");
    assert_eq!(
        plan.query_list[0].const_ray_flags,
        ray_flag::CULL_FRONT_FACING_TRIANGLES | ray_flag::FORCE_OPAQUE,
        "constant-folded bfi 60 value 44 must decode CULL_FRONT (and opaque-only sets FORCE_OPAQUE)"
    );
    assert!(
        plan.attr_loads
            .values()
            .any(|a| a.kind == AttrKind::ObjToWorldRow(0)),
        "expected global_load_dwordx3 @ offset 0 to map to AttrKind::ObjToWorldRow(0)"
    );

    let opts = ShaderOptions { vgprs: 72, ..structures_compute_options() };
    let compiled = translate_gfx10_to_spirv(&code, &opts).expect("translate fspx bvh64 idioms");
    assert!(
        !compiled.uses_bvh64,
        "lifted FSPX bvh64 query must not fall back to SW bvh64"
    );
    spirv_val(&compiled.words).expect("FSPX bvh64 idioms SPIR-V must pass spirv-val");
}

#[test]
fn unlifted_bvh_intersect_errors_under_structures() {
    let mut a = Gfx10Asm::new();
    a.bvh64(40, 10, 2);
    a.sopp(0x01, 0); // s_endpgm
    let code = a.bytes();

    let mut opts = ShaderOptions { vgprs: 48, ..structures_compute_options() };
    let err = translate_gfx10_to_spirv(&code, &opts)
        .expect_err("unlifted bvh intersect under RayNodes::Structures must error")
        .to_string();
    assert!(
        err.contains("image_bvh64_intersect_ray") && err.contains("0x0"),
        "expected error naming instruction and PC offset, got: {err}"
    );

    opts.target.ray_nodes = RayNodes::Native;
    let native = translate_gfx10_to_spirv(&code, &opts).expect("RayNodes::Native keeps RADV.bvh64");
    assert!(native.uses_bvh64);
}

#[test]
fn rq_wave_ballot_paired_wave64_lifts_and_validates() {
    let code = build_synthetic_bvh64_shader(true, true);
    let mut opts = ShaderOptions {
        wave64: true,
        workgroup_size: [64, 1, 1],
        ..structures_compute_options()
    };
    opts.target.wave64 = crate::spirv::Wave64::Paired;
    let compiled = translate_gfx10_to_spirv(&code, &opts)
        .expect("paired wave64 callback shader must lift and translate");
    assert!(!compiled.uses_bvh64);
    let ops = spirv_opcodes(&compiled.words);
    assert!(ops.contains(&OP_RAY_QUERY_INITIALIZE_KHR));
    assert!(ops.contains(&OP_RAY_QUERY_PROCEED_KHR));
    assert!(ops.contains(&OP_RAY_QUERY_CONFIRM_INTERSECTION_KHR));
    spirv_val(&compiled.words).expect("paired wave64 callback shader must pass spirv-val");
}

#[test]
fn rq_paired_w64_callback_readfirstlane_does_not_leak_pending_batch() {
    // Regression test: under single-wave paired wave64 with `scalar_stride > 1`, a
    // `v_readfirstlane_b32` at the end of a `CommitDecision::Always` ray-query callback arm
    // (`rq_cb_commit_capture == None`, `rq_cb_orig_block == Some`) must not stay in `pending_rfl`
    // and leak across the callback arm boundary.
    let mut a = Gfx10Asm::new();
    a.sop2(0x21, 6, 2, iconst(8), None);
    a.sop2(0x0E, 8, 2, 0xFF, Some(0xFFFF_FF00));
    a.sop2(0x0E, 9, 3, 0xFF, Some(0x0000_FFFF));

    a.vop2(0x1A, 1, iconst(8), 0, None);
    a.global_load(0x0E, 2, 1, 0, 0);
    a.global_load(0x0E, 6, 1, 0, 16);

    a.vop1(0x01, 20, 6, None);
    a.vop1(0x01, 21, 7, None);
    a.vop1(0x01, 22, iconst(1), None);
    a.vop1(0x01, 23, vreg(8), None);
    a.vop1(0x01, 24, iconst(0), None);
    a.vop1(0x01, 25, iconst(0), None);
    a.vop1(0x01, 26, iconst(0), None);
    a.vop1(0x01, 27, iconst(0), None);
    a.vop1(0x01, 28, 0xFF, Some(0xFF));
    a.vop1(0x01, 35, 0xFF, Some(0xFE));
    a.vop1(0x01, 29, iconst(0), None);
    a.vop1(0x01, 30, iconst(0), None);
    a.vop1(0x01, 31, iconst(0), None);
    a.vop1(0x01, 32, iconst(0), None);
    a.vop1(0x01, 13, vreg(2), None);
    a.vop1(0x01, 14, vreg(3), None);
    a.vop1(0x01, 15, vreg(4), None);
    a.vop1(0x01, 16, vreg(5), None);
    a.vop1(0x01, 17, vreg(6), None);
    a.vop1(0x01, 18, vreg(7), None);
    a.vop1(0x01, 19, iconst(0), None);
    a.vop1(0x01, 33, iconst(0), None);
    a.vop1(0x01, 34, iconst(0), None);

    let hdr = a.pos();
    a.vop3(0x2FF, 10, 0, iconst(5), vreg(20), 0, 0);
    a.vop3(0x30F, 10, 106, vreg(10), vreg(22), 0, 0);
    a.vop1(0x01, 12, vreg(23), None);
    a.bvh64(40, 10, 2);

    a.vop2(0x16, 44, iconst(3), 22, None);
    a.vop3(0x0C2, 10, 0, iconst(6), vreg(44), 0, 0);
    a.vop3(0x101, 30, 0, vreg(30), vreg(22), 10, 0);
    a.vop3(0x101, 31, 0, vreg(22), vreg(31), 10, 0);
    a.global_load(0x0E, 46, 10, 0x7D, 0);
    a.vop3(0x101, 20, 0, vreg(20), vreg(47), 10, 0);
    a.vop3(0x101, 21, 0, vreg(21), vreg(48), 10, 0);
    a.vop1(0x01, 22, vreg(40), None);

    a.vop2(0x1B, 50, 0xFF, 46, Some(0xFF00_0000));
    a.vop2(0x09, 51, iconst(0), 46, None);
    a.vop3(0x371, 52, 0, vreg(51), iconst(3), iconst(0), 0);
    a.vop2(0x1A, 53, iconst(2), 52, None);
    a.vop3(0x14A, 29, 0, iconst(60), vreg(53), vreg(29), 0);

    a.vop1(0x2A, 54, vreg(41), None);
    a.vop2(0x08, 55, vreg(54), 40, None);
    a.vop3(0x149, 56, 0, vreg(29), iconst(2), iconst(2), 0);
    a.vop3(0x004, 12, 0, iconst(0), vreg(55), 0, 0);
    a.vop3(0x001, 14, 0, vreg(55), vreg(23), 0, 0);
    a.vop2(0x08, 57, vreg(54), 42, None);
    a.vop2(0x08, 58, vreg(54), 43, None);
    a.vop3(0x001, 16, 0, iconst(0), vreg(54), 0, 0);
    a.vop3_lit(0x101, 59, 0, 0xFF, vreg(35), 16, 0xFF);
    a.vop2(0x1D, 60, vreg(59), 56, None);

    // Callback with `CommitDecision::Never` (`rq_cb_commit_capture == None`) ending with a
    // non-uniform `v_readfirstlane_b32` whose SGPR destination must not linger in `pending_rfl`.
    a.sop1(0x04, 18, 126, None);
    a.vop3(0x0D5, 126, 0, iconst(1), vreg(46), 0, 0);
    let skip_cb = a.sopp(0x08, 0);
    a.vop2(0x25, 32, iconst(1), 32, None);
    a.vop1(0x02, 32, vreg(32), None); // v_readfirstlane_b32 s32, v32 (last op in callback!)
    let after_cb = a.pos();
    a.patch_branch(skip_cb, after_cb);
    a.sop2(0x11, 126, 126, 18, None);

    let latch = a.sopp(0x09, 0);
    a.patch_branch(latch, hdr);

    // Two consecutive non-uniform `v_readfirstlane_b32` outside the loop so `scalar_stride >= 2`.
    a.vop1(0x02, 30, vreg(32), None);
    a.vop1(0x02, 31, vreg(23), None);
    a.sop2(0x00, 30, 30, 31, None);
    a.sop2(0x00, 30, 30, 32, None);
    a.vop1(0x01, 33, 30, None);
    a.global_store(0x1C, 1, 33, 0, 32);
    a.global_store(0x1C, 1, 24, 0, 36);
    a.global_store(0x1C, 1, 23, 0, 40);
    a.global_store(0x1C, 1, 26, 0, 44);
    a.global_store(0x1C, 1, 27, 0, 48);
    a.global_store(0x1C, 1, 28, 0, 52);
    a.global_store(0x1C, 1, 32, 0, 56);
    a.sopp(0x01, 0);

    let code = a.bytes();
    let cfg = crate::spirv::cfg::Cfg::build(&code, true, 0).unwrap();
    let opts = ShaderOptions {
        stage: crate::spirv::ShaderStage::Compute,
        wave64: true,
        vgprs: 112,
        user_sgpr_count: 6,
        workgroup_size: [64, 1, 1],
        target: Target {
            wave64: crate::spirv::Wave64::Paired,
            ray_nodes: RayNodes::Structures,
            ..Target::default()
        },
        ..ShaderOptions::default()
    };
    let rq = super::analyze(&cfg, true);
    assert!(
        rq.query_list.iter().any(|q| q
            .callback
            .as_ref()
            .is_some_and(|cb| matches!(cb.commit_decision, super::CommitDecision::Always | super::CommitDecision::Never))),
        "test must lift a ray query with Always/Never callback (rq_cb_commit_capture == None)"
    );
    let lane_regs = crate::spirv::execflow::lane_regs(&cfg, true);
    let w64_plan =
        crate::spirv::wave64::Wave64Plan::analyze(&cfg, &opts, [64, 1, 1], false, &lane_regs, &rq);
    assert!(
        w64_plan.scalar_stride >= 2,
        "test must enable batched readfirstlane (scalar_stride={})",
        w64_plan.scalar_stride
    );

    let compiled = translate_gfx10_to_spirv(&code, &opts)
        .expect("paired wave64 callback with trailing v_readfirstlane_b32 must translate");
    assert!(!compiled.uses_bvh64);
    spirv_val(&compiled.words)
        .expect("paired wave64 callback with trailing v_readfirstlane_b32 must pass spirv-val");
}

#[test]
fn rebased_tlas_checks_title_address_and_bounds_before_accel_convert() {
    let code = build_synthetic_bvh64_shader(false, false);
    let mut opts = structures_compute_options();
    opts.target.descriptors = crate::spirv::Descriptors::Indexed;
    opts.target.addresses = crate::spirv::Addresses::Rebased;
    let compiled = translate_gfx10_to_spirv(&code, &opts)
        .expect("translate lifted opaque bvh64 under Rebased + Indexed");
    let ops = spirv_opcodes(&compiled.words);
    let conv_pos = ops
        .iter()
        .position(|&op| op == OP_CONVERT_U_TO_ACCELERATION_STRUCTURE_KHR)
        .expect("expected OpConvertUToAccelerationStructureKHR");
    let before = &ops[..conv_pos];
    assert!(
        before.contains(&OP_I_NOT_EQUAL),
        "expected non-zero title TLAS check before OpConvertUToAccelerationStructureKHR"
    );
    assert!(
        before.contains(&OP_U_LESS_THAN_EQUAL),
        "expected Rebased arena bounds check before OpConvertUToAccelerationStructureKHR"
    );
    spirv_val(&compiled.words).expect("rebased lifted opaque bvh64 must pass spirv-val");
}

#[test]
fn block_reads_keep_pre_loop_walk_inputs_live() {
    let code = build_synthetic_bvh64_shader(false, false);
    let mut cfg = Cfg::build(&code, false, 112).unwrap();
    let plan = analyze(&cfg, false);
    assert_eq!(plan.query_count(), 1);
    let orig_x_vgpr = match plan.query_list[0].origin_srcs[0] {
        InputSrc::Reg(Reg::V(r)) => r as usize,
        other => panic!("expected VGPR origin_srcs[0], got {other:?}"),
    };
    plan.apply_to_cfg(&mut cfg, false);

    let (_, vgpr_out_without) = cfg.compute_vgpr_liveness(false, false, &[], |_, _| {});
    assert!(
        !vgpr_out_without[0][orig_x_vgpr],
        "expected v{orig_x_vgpr} (origin.x) to look dead at B0 exit without collect_block_reads"
    );

    let (_, vgpr_out_with) = cfg.compute_vgpr_liveness(false, false, &[], |b, vgpr| {
        let mut sgpr = [false; 128];
        let mut scc = false;
        plan.collect_block_reads(b, false, &mut sgpr, vgpr, &mut scc);
    });
    assert!(
        vgpr_out_with[0][orig_x_vgpr],
        "collect_block_reads must keep pre-loop v{orig_x_vgpr} (origin.x) live at B0 exit"
    );

    let mut opts = structures_compute_options();
    opts.target.nvidia_shapes = true;
    let compiled = translate_gfx10_to_spirv(&code, &opts)
        .expect("translate lifted opaque bvh64 with NVIDIA's shapes");
    spirv_val(&compiled.words).expect("lifted shader with NVIDIA's shapes must pass spirv-val");
}

#[test]
fn null_tlas_counter_emits_guarded_atomic_add_and_validates() {
    let code = build_synthetic_bvh64_shader(false, false);
    for (descriptors, addresses) in [
        (crate::spirv::Descriptors::Raw, crate::spirv::Addresses::Identity),
        (crate::spirv::Descriptors::Indexed, crate::spirv::Addresses::Rebased),
    ] {
        let mut opts = structures_compute_options();
        opts.target.descriptors = descriptors;
        opts.target.addresses = addresses;
        let without = translate_gfx10_to_spirv(&code, &opts).expect("translate without counter");
        assert!(
            !spirv_opcodes(&without.words).contains(&OP_ATOMIC_I_ADD),
            "expected no atomic add when rq_null_tlas_counter is None"
        );

        opts.rq_null_tlas_counter = Some((1u64 << 37) - (20 << 20));
        let with = translate_gfx10_to_spirv(&code, &opts).expect("translate with counter");
        let ops = spirv_opcodes(&with.words);
        let init_pos = ops
            .iter()
            .position(|&op| op == OP_RAY_QUERY_INITIALIZE_KHR)
            .expect("expected OpRayQueryInitializeKHR");
        assert!(
            ops[..init_pos].contains(&OP_ATOMIC_I_ADD),
            "expected guarded OpAtomicIAdd for null-TLAS counter before OpRayQueryInitializeKHR"
        );
        spirv_val(&with.words).expect("null-TLAS counter shader must pass spirv-val");
    }
}

#[derive(Debug)]
struct TlasKeyCheck {
    query_idx: usize,
    base_lo_var: Option<u32>,
    base_lo_stores_before_load: usize,
    base_lo_select_stores_before_load: usize,
    base_hi_var: Option<u32>,
    base_hi_stores_before_load: usize,
    base_hi_select_stores_before_load: usize,
}

fn inspect_tlas_key_stores(words: &[u32]) -> Vec<TlasKeyCheck> {
    use std::collections::{HashMap, HashSet};

    let mut fn_vars: HashSet<u32> = HashSet::new();
    let mut defs: HashMap<u32, (u32, Vec<u32>, usize)> = HashMap::new();
    let mut stores: HashMap<u32, Vec<(usize, u32)>> = HashMap::new();
    let mut const_u32: HashMap<u32, u32> = HashMap::new();
    let mut converts: Vec<(usize, u32)> = Vec::new();

    for (idx, (op, args)) in spirv_ops(words).enumerate() {
        match (op, args) {
            (OP_CONSTANT, [_, id, value]) => { const_u32.insert(*id, *value); }
            (OP_VARIABLE, [_, id, SC_FUNCTION, ..]) => { fn_vars.insert(*id); }
            (OP_STORE, [ptr, value, ..]) => stores.entry(*ptr).or_default().push((idx, *value)),
            (OP_CONVERT_U_TO_ACCELERATION_STRUCTURE_KHR, [_, _, address, ..]) => converts.push((idx, *address)),
            (OP_LOAD | OP_BITWISE_AND | OP_BITWISE_OR | OP_SHIFT_LEFT_LOGICAL | OP_U_CONVERT
            | OP_I_ADD | OP_BITCAST | OP_COMPOSITE_CONSTRUCT | OP_SELECT, [_, id, operands @ ..]) => {
                defs.insert(*id, (op, operands.to_vec(), idx));
            }
            _ => {}
        }
    }

    let unwrap_to_fn_var = |mut id: u32| -> Option<(u32, usize)> {
        for _ in 0..8 {
            let &(op, ref ops, def_idx) = defs.get(&id)?;
            match op {
                OP_LOAD => {
                    let ptr = ops[0];
                    return fn_vars.contains(&ptr).then_some((ptr, def_idx));
                }
                OP_U_CONVERT | OP_BITCAST | OP_BITWISE_AND => {
                    id = ops[0];
                }
                _ => return None,
            }
        }
        None
    };

    let count_nonzero_before = |var: u32, load_idx: usize| -> usize {
        stores
            .get(&var)
            .map_or(0, |s| {
                s.iter()
                    .filter(|&&(si, val)| si < load_idx && const_u32.get(&val) != Some(&0))
                    .count()
            })
    };
    let count_select_before = |var: u32, load_idx: usize| -> usize {
        stores.get(&var).map_or(0, |s| {
            s.iter()
                .filter(|&&(si, val)| {
                    si < load_idx && defs.get(&val).is_some_and(|d| d.0 == OP_SELECT)
                })
                .count()
        })
    };

    let mut out = Vec::with_capacity(converts.len());
    for (query_idx, &(_conv_idx, addr_id)) in converts.iter().enumerate() {
        let mut cur = addr_id;
        if let Some(&(OP_I_ADD, ref ops, _)) = defs.get(&cur) {
            for &cand in ops {
                if defs.get(&cand).is_some_and(|d| d.0 == OP_SHIFT_LEFT_LOGICAL) {
                    cur = cand;
                    break;
                }
            }
        }
        let shifted_va = match defs.get(&cur) {
            Some(&(OP_SHIFT_LEFT_LOGICAL, ref ops, _)) => ops[0],
            _ => cur,
        };
        let unpacked = match defs.get(&shifted_va) {
            Some(&(OP_BITCAST, ref ops, _)) => ops[0],
            _ => shifted_va,
        };
        let (lo_src, hi_src) = match defs.get(&unpacked) {
            Some(&(OP_COMPOSITE_CONSTRUCT, ref ops, _)) if ops.len() >= 2 => (ops[0], ops[1]),
            Some(&(OP_BITWISE_OR, ref ops, _)) => {
                let (a, b) = (ops[0], ops[1]);
                if defs.get(&b).is_some_and(|d| d.0 == OP_SHIFT_LEFT_LOGICAL) {
                    (a, defs[&b].1[0])
                } else if defs.get(&a).is_some_and(|d| d.0 == OP_SHIFT_LEFT_LOGICAL) {
                    (b, defs[&a].1[0])
                } else {
                    (a, b)
                }
            }
            _ => (unpacked, unpacked),
        };

        let (base_lo_var, base_lo_stores_before_load, base_lo_select_stores_before_load) =
            unwrap_to_fn_var(lo_src).map_or((None, 0, 0), |(v, li)| {
                (Some(v), count_nonzero_before(v, li), count_select_before(v, li))
            });
        let (base_hi_var, base_hi_stores_before_load, base_hi_select_stores_before_load) =
            unwrap_to_fn_var(hi_src).map_or((None, 0, 0), |(v, li)| {
                (Some(v), count_nonzero_before(v, li), count_select_before(v, li))
            });

        out.push(TlasKeyCheck {
            query_idx,
            base_lo_var,
            base_lo_stores_before_load,
            base_lo_select_stores_before_load,
            base_hi_var,
            base_hi_stores_before_load,
            base_hi_select_stores_before_load,
        });
    }
    out
}

#[test]
fn two_query_nvidia_shapes_keep_second_tlas_key_live() {
    let mut a = Gfx10Asm::new();

    a.sop2(0x21, 6, 2, iconst(8), None); // s_lshr_b64 s[6:7], s[2:3], 8
    a.sop2(0x21, 20, 16, iconst(8), None); // s_lshr_b64 s[20:21], s[16:17], 8

    a.vop2(0x1A, 1, iconst(8), 0, None);
    a.global_load(0x0E, 2, 1, 0, 0);
    a.global_load(0x0E, 6, 1, 0, 16);

    a.vop1(0x01, 26, 6, None);
    a.vop1(0x01, 27, 7, None);
    a.vop1(0x01, 22, iconst(1), None);
    a.vop1(0x01, 23, vreg(8), None);
    a.vop1(0x01, 24, iconst(0), None);
    a.vop1(0x01, 25, iconst(0), None);
    a.vop1(0x01, 29, iconst(0), None);
    a.vop1(0x01, 30, iconst(0), None);
    a.vop1(0x01, 31, iconst(0), None);
    a.vop1(0x01, 13, vreg(2), None);
    a.vop1(0x01, 14, vreg(3), None);
    a.vop1(0x01, 15, vreg(4), None);
    a.vop1(0x01, 16, vreg(5), None);
    a.vop1(0x01, 17, vreg(6), None);
    a.vop1(0x01, 18, vreg(7), None);
    a.vop1(0x01, 19, iconst(0), None);
    a.vop1(0x01, 20, iconst(0), None);
    a.vop1(0x01, 21, iconst(0), None);

    let q0_hdr = a.pos();
    a.vop3(0x2FF, 10, 0, iconst(5), vreg(26), 0, 0);
    a.vop3(0x30F, 10, 106, vreg(10), vreg(22), 0, 0);
    a.vop1(0x01, 12, vreg(23), None);
    a.bvh64(40, 10, 2);
    a.vop2(0x16, 44, iconst(3), 22, None);
    a.vop3(0x0C2, 10, 0, iconst(6), vreg(44), 0, 0);
    a.vop3(0x101, 30, 0, vreg(30), vreg(22), 10, 0);
    a.vop3(0x101, 31, 0, vreg(22), vreg(31), 10, 0);
    a.global_load(0x0E, 46, 10, 0x7D, 0);
    a.vop3(0x101, 26, 0, vreg(26), vreg(47), 10, 0);
    a.vop3(0x101, 27, 0, vreg(27), vreg(48), 10, 0);
    a.vop1(0x01, 22, vreg(40), None);
    a.vop2(0x1B, 50, 0xFF, 46, Some(0xFF00_0000));
    a.vop2(0x09, 51, iconst(0), 46, None);
    a.vop3(0x371, 52, 0, vreg(51), iconst(3), iconst(0), 0);
    a.vop2(0x1A, 53, iconst(2), 52, None);
    a.vop3(0x14A, 29, 0, iconst(60), vreg(53), vreg(29), 0);
    a.vop1(0x2A, 54, vreg(41), None);
    a.vop2(0x08, 55, vreg(54), 40, None);
    a.vop3(0x149, 56, 0, vreg(29), iconst(2), iconst(2), 0);
    a.vop3(0x004, 12, 0, iconst(0), vreg(55), 0, 0);
    a.vop3(0x001, 14, 0, vreg(55), vreg(23), 0, 0);
    a.vop1(0x01, 23, vreg(55), None);
    a.vop1(0x01, 24, vreg(30), None);
    let q0_latch = a.sopp(0x09, 0);
    a.patch_branch(q0_latch, q0_hdr);

    a.global_store(0x1C, 1, 23, 0, 32);
    a.global_store(0x1C, 1, 24, 0, 36);

    a.vop3(0x0D5, 126, 0, iconst(0), vreg(0), 0, 0); // v_cmpx_ne_u32 exec, 0, v0
    a.vop1(0x01, 60, 20, None);
    a.vop1(0x01, 61, 21, None);
    a.vop1(0x01, 62, iconst(1), None);
    a.vop1(0x01, 63, vreg(8), None);
    a.vop1(0x01, 64, iconst(0), None);
    a.vop1(0x01, 65, iconst(0), None);
    a.vop1(0x01, 69, iconst(0), None);
    a.vop1(0x01, 70, iconst(0), None);
    a.vop1(0x01, 71, iconst(0), None);

    a.push(0xBF00_0000 | (iconst(0) << 8) | 4); // s_cmp_eq_u32 s4, 0
    let skip_q1 = a.sopp(0x05, 0); // s_cbranch_scc1 after_q1

    let barrier_loop = a.pos();
    a.push(0xBF00_0000 | (iconst(0) << 8) | 5); // s_cmp_eq_u32 s5, 0
    let barrier_back = a.sopp(0x04, 0); // s_cbranch_scc0 barrier_loop
    a.patch_branch(barrier_back, barrier_loop);

    let q1_hdr = a.pos();
    a.vop3(0x2FF, 10, 0, iconst(5), vreg(60), 0, 0);
    a.vop3(0x30F, 10, 106, vreg(10), vreg(62), 0, 0);
    a.vop1(0x01, 12, vreg(63), None);
    a.bvh64(40, 10, 16);
    a.vop2(0x16, 44, iconst(3), 62, None);
    a.vop3(0x0C2, 10, 0, iconst(6), vreg(44), 0, 0);
    a.vop3(0x101, 70, 0, vreg(70), vreg(62), 10, 0);
    a.vop3(0x101, 71, 0, vreg(62), vreg(71), 10, 0);
    a.global_load(0x0E, 46, 10, 0x7D, 0);
    a.vop3(0x101, 60, 0, vreg(60), vreg(47), 10, 0);
    a.vop3(0x101, 61, 0, vreg(61), vreg(48), 10, 0);
    a.vop1(0x01, 62, vreg(40), None);
    a.vop2(0x1B, 50, 0xFF, 46, Some(0xFF00_0000));
    a.vop2(0x09, 51, iconst(0), 46, None);
    a.vop3(0x371, 52, 0, vreg(51), iconst(3), iconst(0), 0);
    a.vop2(0x1A, 53, iconst(2), 52, None);
    a.vop3(0x14A, 69, 0, iconst(60), vreg(53), vreg(69), 0);
    a.vop1(0x2A, 54, vreg(41), None);
    a.vop2(0x08, 55, vreg(54), 40, None);
    a.vop3(0x149, 56, 0, vreg(69), iconst(2), iconst(2), 0);
    a.vop3(0x004, 12, 0, iconst(0), vreg(55), 0, 0);
    a.vop3(0x001, 14, 0, vreg(55), vreg(63), 0, 0);
    a.vop1(0x01, 63, vreg(55), None);
    a.vop1(0x01, 64, vreg(70), None);
    let q1_latch = a.sopp(0x09, 0);
    a.patch_branch(q1_latch, q1_hdr);

    a.global_store(0x1C, 1, 63, 0, 44);
    a.global_store(0x1C, 1, 64, 0, 48);

    let after_q1 = a.pos();
    a.patch_branch(skip_q1, after_q1);
    a.sopp(0x01, 0);

    let code = a.bytes();
    let mut cfg = Cfg::build(&code, false, 80).unwrap();
    let plan = analyze(&cfg, false);
    assert_eq!(plan.query_count(), 2, "expected both Q0 and Q1 to lift");
    plan.apply_to_cfg(&mut cfg, false);

    let q1 = &plan.query_list[1];
    assert_eq!(q1.tlas.base_lo, InputSrc::Reg(Reg::V(60)));
    assert_eq!(q1.tlas.base_hi, InputSrc::Reg(Reg::V(61)));

    let q1_preds: Vec<usize> = (0..cfg.blocks.len())
        .filter(|&b| cfg.successors(b).contains(&q1.header))
        .collect();
    assert!(!q1_preds.is_empty());

    let exec_in = crate::spirv::execflow::analyze(&cfg, false, false, false, &plan);
    let (v_in_no, v_out_no) = cfg.compute_vgpr_liveness(false, false, &exec_in, |_, _| {});
    let (v_in_rq, v_out_rq) = cfg.compute_vgpr_liveness(false, false, &exec_in, |b, u| {
        let mut s = [false; 128];
        let mut sc = false;
        plan.collect_block_reads(b, false, &mut s, u, &mut sc);
    });
    assert!(!v_in_no[q1.header][60], "without rq hook, Q1 v60 must look dead");
    assert!(v_in_rq[q1.header][60], "with rq hook, Q1 v60 must be live-in");
    let exec_live_no =
        crate::spirv::execflow::vgpr_live_in(&cfg, &exec_in, false, false, &Plan::default());
    let exec_live_rq = crate::spirv::execflow::vgpr_live_in(&cfg, &exec_in, false, false, &plan);
    assert!(
        !exec_live_no[q1.header].contains(60),
        "without rq plan, execflow::vgpr_live_in must see Q1 v60 as dead"
    );
    assert!(
        exec_live_rq[q1.header].contains(60),
        "with rq plan, execflow::vgpr_live_in must keep Q1 v60 live-in"
    );
    for &p in &q1_preds {
        assert!(!v_out_no[p][60], "without rq hook, Q1 pred B{p} v60 must look dead");
        assert!(v_out_rq[p][60], "with rq hook, Q1 pred B{p} v60 must be live-out");
    }

    let obs_no = cfg.compute_vgpr_inactive_obs(false, false, &exec_in, &v_out_rq, &Plan::default());
    let obs_rq = cfg.compute_vgpr_inactive_obs(false, false, &exec_in, &v_out_rq, &plan);
    for &p in &q1_preds {
        assert_eq!(
            (obs_no[p][60 >> 6] >> (60 & 63)) & 1,
            0,
            "without rq hook, Q1 pred B{p} must not observe v60"
        );
        assert_eq!(
            (obs_rq[p][60 >> 6] >> (60 & 63)) & 1,
            1,
            "with rq hook, Q1 pred B{p} must observe v60"
        );
    }

    let mut opts = ShaderOptions {
        vgprs: 80,
        user_sgpr_count: 20,
        ..structures_compute_options()
    };
    opts.target.nvidia_shapes = true;
    let compiled = translate_gfx10_to_spirv(&code, &opts).expect("translate two-query shader");
    assert!(!compiled.uses_bvh64);
    spirv_val(&compiled.words).expect("two-query SPIR-V must pass spirv-val");
    let checks = inspect_tlas_key_stores(&compiled.words);
    assert_eq!(checks.len(), 2, "expected 2 OpConvertUToAccelerationStructureKHR");
    for c in &checks {
        assert!(
            c.base_lo_var.is_some() && c.base_lo_stores_before_load > 0,
            "Q{}: TLAS base_lo var {:?} missing OpStore before OpLoad ({c:?})",
            c.query_idx,
            c.base_lo_var
        );
        assert!(
            c.base_hi_var.is_some() && c.base_hi_stores_before_load > 0,
            "Q{}: TLAS base_hi var {:?} missing OpStore before OpLoad ({c:?})",
            c.query_idx,
            c.base_hi_var
        );
    }
    assert!(
        checks[1].base_lo_select_stores_before_load > 0
            && checks[1].base_hi_select_stores_before_load > 0,
        "Q1: narrowed-EXEC TLAS key write lost OpSelect masking (missing compute_vgpr_inactive_obs rq hook?): {:?}",
        checks[1]
    );
}

#[test]
fn paired_coop_barrier_ray_query_refuses_cleanly() {
    let base = build_synthetic_bvh64_shader(true, true);
    assert_eq!(
        &base[base.len() - 4..],
        &0xBF81_0000u32.to_le_bytes(),
        "expected synthetic bvh64 shader to end with s_endpgm"
    );

    let bypass_tail: &[u32] = &[
        0x7DA8_0088, // v_cmpx_gt_u32 exec, 8, v0
        0xBF88_0001, // s_cbranch_execz +1 -> skip B1 to B2
        0xBF8A_0000, // B1: s_barrier
        0xBF8A_0000, // B2: s_barrier
        0xBF81_0000, // s_endpgm
    ];
    let vcc_tail: &[u32] = &[
        0x7D88_0088, // v_cmp_gt_u32 vcc, 8, v0
        0xBF86_0001, // s_cbranch_vccz +1 -> skip s_barrier
        0xBF8A_0000, // s_barrier
        0xBF81_0000, // s_endpgm
    ];

    let mut opts = structures_compute_options();
    opts.wave64 = true;
    opts.target.wave64 = crate::spirv::Wave64::Paired;
    opts.target.nvidia_shapes = true;
    for (pattern, tail, barrier) in [
        ("ballot", &[0xBF81_0000][..], false),
        ("bypass", bypass_tail, true),
        ("vcc", vcc_tail, true),
    ] {
        let mut code = base[..base.len() - 4].to_vec();
        code.extend(tail.iter().flat_map(|w| w.to_le_bytes()));
        let mut cfg = Cfg::build(&code, true, 112).unwrap();
        let rq = analyze(&cfg, true);
        assert_eq!(rq.query_count(), 1, "{pattern}");
        assert!(rq.has_any_callback(), "{pattern}");
        rq.apply_to_cfg(&mut cfg, true);
        let lane_regs = crate::spirv::execflow::lane_regs(&cfg, true);
        for wg in [[64, 1, 1], [128, 1, 1]] {
            opts.workgroup_size = wg;
            let w64 = crate::spirv::wave64::Wave64Plan::analyze(&cfg, &opts, wg, false, &lane_regs, &rq);
            assert_eq!(w64.coop_barrier, barrier, "{pattern} wg={wg:?}");
            let result = translate_gfx10_to_spirv(&code, &opts);
            if barrier {
                let err = result.expect_err("cooperative barrier with paired ray query");
                assert!(matches!(err, crate::spirv::SpirvError::Lowering(_)), "{pattern} wg={wg:?}: {err:?}");
            } else {
                assert!(w64.active && w64.needs_ballot, "wg={wg:?}: {w64:?}");
                let compiled = result.unwrap_or_else(|e| panic!("paired callback wg={wg:?}: {e}"));
                assert!(!compiled.uses_bvh64);
                spirv_val(&compiled.words).unwrap_or_else(|e| panic!("paired callback wg={wg:?}: {e}"));
            }
        }
    }
}

fn emit_synthetic_opaque_bvh64_loop(
    a: &mut Gfx10Asm,
    tlas_srsrc: u32,
    shr8_s: u32,
    hit_inst_v: u32,
    hit_tri_v: u32,
) {
    a.vop1(0x01, 20, shr8_s, None);
    a.vop1(0x01, 21, shr8_s + 1, None);
    a.vop1(0x01, 22, iconst(1), None);
    a.vop1(0x01, 23, vreg(8), None);
    a.vop1(0x01, hit_inst_v, iconst(0), None);
    a.vop1(0x01, hit_tri_v, iconst(0), None);
    a.vop1(0x01, 26, iconst(0), None);
    a.vop1(0x01, 27, iconst(0), None);
    a.vop1(0x01, 28, 0xFF, Some(0xFF));
    a.vop1(0x01, 35, 0xFF, Some(0xFE));
    a.vop1(0x01, 29, iconst(0), None);
    a.vop1(0x01, 30, iconst(0), None);
    a.vop1(0x01, 31, iconst(0), None);
    a.vop1(0x01, 13, vreg(2), None);
    a.vop1(0x01, 14, vreg(3), None);
    a.vop1(0x01, 15, vreg(4), None);
    a.vop1(0x01, 16, vreg(5), None);
    a.vop1(0x01, 17, vreg(6), None);
    a.vop1(0x01, 18, vreg(7), None);
    a.vop1(0x01, 19, iconst(0), None);

    let hdr = a.pos();
    a.vop3(0x2FF, 10, 0, iconst(5), vreg(20), 0, 0);
    a.vop3(0x30F, 10, 106, vreg(10), vreg(22), 0, 0);
    a.vop1(0x01, 12, vreg(23), None);
    a.bvh64(40, 10, tlas_srsrc);

    a.vop2(0x16, 44, iconst(3), 22, None);
    a.vop3(0x0C2, 10, 0, iconst(6), vreg(44), 0, 0);
    a.vop3(0x101, 30, 0, vreg(30), vreg(22), 10, 0);
    a.vop3(0x101, 31, 0, vreg(22), vreg(31), 10, 0);
    a.global_load(0x0E, 46, 10, 0x7D, 0);
    a.vop3(0x101, 20, 0, vreg(20), vreg(47), 10, 0);
    a.vop3(0x101, 21, 0, vreg(21), vreg(48), 10, 0);
    a.vop1(0x01, 22, vreg(40), None);

    a.vop2(0x1B, 50, 0xFF, 46, Some(0xFF00_0000));
    a.vop2(0x09, 51, iconst(0), 46, None);
    a.vop3(0x371, 52, 0, vreg(51), iconst(3), iconst(0), 0);
    a.vop2(0x1A, 53, iconst(2), 52, None);
    a.vop3(0x14A, 29, 0, iconst(60), vreg(53), vreg(29), 0);

    a.vop1(0x2A, 54, vreg(41), None);
    a.vop2(0x08, 55, vreg(54), 40, None);
    a.vop3(0x149, 56, 0, vreg(29), iconst(2), iconst(2), 0);
    a.vop3(0x004, 12, 0, iconst(0), vreg(55), 0, 0);
    a.vop3(0x001, 14, 0, vreg(55), vreg(23), 0, 0);
    a.vop2(0x08, 57, vreg(54), 42, None);
    a.vop2(0x08, 58, vreg(54), 43, None);
    a.vop3(0x001, 16, 0, iconst(0), vreg(54), 0, 0);
    a.vop3_lit(0x101, 59, 0, 0xFF, vreg(35), 16, 0xFF);
    a.vop2(0x1D, 60, vreg(59), 56, None);

    a.vop1(0x01, 23, vreg(55), None);
    a.vop1(0x01, hit_inst_v, vreg(30), None);
    a.vop1(0x01, hit_tri_v, vreg(31), None);
    a.vop1(0x01, 26, vreg(57), None);
    a.vop1(0x01, 27, vreg(58), None);
    a.vop1(0x01, 28, vreg(60), None);

    let latch = a.sopp(0x09, 0);
    a.patch_branch(latch, hdr);
}

#[test]
fn merged_post_loop_single_phi_lifts_and_validates() {
    let mut a = Gfx10Asm::new();
    a.sop2(0x21, 6, 2, iconst(8), None);
    a.sop2(0x21, 28, 24, iconst(8), None);
    a.vop2(0x1A, 1, iconst(8), 0, None);
    a.global_load(0x0E, 2, 1, 0, 0);
    a.global_load(0x0E, 6, 1, 0, 16);

    a.sop2(0x0E, 30, 30, iconst(1), None); // s_and_b32 s30, s30, 1 (sets scc)
    let br_q1 = a.sopp(0x04, 0); // s_cbranch_scc0 q1

    emit_synthetic_opaque_bvh64_loop(&mut a, 2, 6, 24, 25);
    a.vop1(0x01, 60, 6, None); // v60 = tlas0_shr8_lo
    a.vop1(0x01, 61, 7, None);
    let br_merge = a.sopp(0x02, 0); // s_branch merge

    let q1_pos = a.pos();
    a.patch_branch(br_q1, q1_pos);
    emit_synthetic_opaque_bvh64_loop(&mut a, 24, 28, 24, 25);
    a.vop1(0x01, 60, 28, None); // v60 = tlas1_shr8_lo
    a.vop1(0x01, 61, 29, None);

    let merge_pos = a.pos();
    a.patch_branch(br_merge, merge_pos);
    a.vop3(0x2FF, 60, 0, iconst(8), vreg(60), 0, 0); // v_lshlrev_b64 v[60:61], 8, v[60:61]
    a.vop2(0x1B, 60, 0xFF, 60, Some(0xFFFF_FF00)); // v_and_b32 v60, 0xffff_ff00, v60
    a.vop2(0x16, 62, iconst(3), 24, None);
    a.vop1(0x01, 63, iconst(0), None);
    a.vop3(0x2FF, 62, 0, iconst(6), vreg(62), 0, 0);
    a.vop3(0x30F, 64, 106, vreg(60), vreg(62), 0, 0);
    a.vop1(0x01, 65, vreg(61), None);
    a.global_load(0x0C, 70, 64, 0x7D, 48); // InstanceId
    a.global_load(0x0C, 71, 64, 0x7D, 52); // InstanceContribution
    a.global_load(0x0C, 72, 64, 0x7D, 112); // InstanceIndex
    a.global_load(0x0C, 73, 64, 0x7D, 60); // BlasBase (dead)
    a.vop1(0x01, 74, iconst(0), None);
    a.vop3(0x2FF, 66, 0, iconst(8), vreg(73), 0, 0);
    a.vop2(0x16, 68, iconst(3), 25, None);
    a.vop1(0x01, 69, iconst(0), None);
    a.vop3(0x2FF, 68, 0, iconst(6), vreg(68), 0, 0);
    a.vop3(0x30F, 68, 106, vreg(66), vreg(68), 0, 0);
    a.vop1(0x01, 69, vreg(67), None);
    a.global_load(0x0C, 75, 68, 0x7D, 48); // GeometryIndexShl8
    a.global_store(0x1C, 1, 70, 0, 32);
    a.global_store(0x1C, 1, 71, 0, 36);
    a.global_store(0x1C, 1, 72, 0, 40);
    a.global_store(0x1C, 1, 75, 0, 44);
    a.sopp(0x01, 0); // s_endpgm

    let code = a.bytes();
    let cfg = Cfg::build(&code, false, 80).unwrap();
    let plan = analyze(&cfg, false);
    assert_eq!(plan.query_count(), 2);
    assert_eq!(plan.merged_queries.len(), 1, "expected 1 MergedQuery at B_merge");
    assert_eq!(plan.merged_queries[0].queries, vec![0, 1]);
    assert!(plan.unrewritten_hit_loads.is_empty(), "{:?}", plan.unrewritten_hit_loads);
    assert!(
        plan.attr_loads.values().all(|al| al.source == AttrSource::Merged(0)),
        "all shared post-loop loads must use AttrSource::Merged(0)"
    );

    let mut opts = structures_compute_options();
    opts.vgprs = 80;
    opts.target.nvidia_shapes = true;
    let compiled = translate_gfx10_to_spirv(&code, &opts).expect("translate merged single-PHI");
    assert!(!compiled.uses_bvh64);
    spirv_val(&compiled.words).expect("spirv-val merged single-PHI");
}

#[test]
fn merged_post_loop_cascaded_phi_lifts_and_validates() {
    let mut a = Gfx10Asm::new();
    a.sop2(0x21, 6, 2, iconst(8), None);
    a.sop2(0x21, 28, 24, iconst(8), None);
    a.vop2(0x1A, 1, iconst(8), 0, None);
    a.global_load(0x0E, 2, 1, 0, 0);
    a.global_load(0x0E, 6, 1, 0, 16);

    a.sop1(0x03, 32, 126, None); // s_mov_b32 s32, exec_lo
    emit_synthetic_opaque_bvh64_loop(&mut a, 2, 6, 24, 25);
    a.sop2(0x10, 126, 126, 32, None); // s_or_b32 exec_lo, exec_lo, s32
    a.vop1(0x01, 60, 6, None);
    a.vop1(0x01, 61, 7, None);
    a.sop2(0x0E, 30, 30, iconst(1), None);
    let br_m2 = a.sopp(0x04, 0); // s_cbranch_scc0 B_m2 (direct Q0 edge)

    a.sop2(0x0E, 31, 31, iconst(1), None);
    let br_m1 = a.sopp(0x04, 0); // s_cbranch_scc0 B_m1 (second Q0 edge)

    emit_synthetic_opaque_bvh64_loop(&mut a, 24, 28, 24, 25);
    a.sop2(0x10, 126, 126, 32, None); // s_or_b32 exec_lo, exec_lo, s32
    a.vop1(0x01, 60, 28, None);
    a.vop1(0x01, 61, 29, None);

    let m1_pos = a.pos();
    a.patch_branch(br_m1, m1_pos);
    a.vop1(0x01, 24, vreg(24), None); // keep B_m1 non-empty

    let m2_pos = a.pos();
    a.patch_branch(br_m2, m2_pos);
    a.vop3(0x2FF, 60, 0, iconst(8), vreg(60), 0, 0);
    a.vop2(0x1B, 60, 0xFF, 60, Some(0xFFFF_FF00));
    a.vop2(0x16, 62, iconst(3), 24, None);
    a.vop1(0x01, 63, iconst(0), None);
    a.vop3(0x2FF, 62, 0, iconst(6), vreg(62), 0, 0);
    a.vop3(0x30F, 64, 106, vreg(60), vreg(62), 0, 0);
    a.vop1(0x01, 65, vreg(61), None);
    a.global_load(0x0C, 70, 64, 0x7D, 48); // InstanceId
    a.global_store(0x1C, 1, 70, 0, 32);
    a.sopp(0x01, 0);

    let code = a.bytes();
    let cfg = Cfg::build(&code, false, 80).unwrap();
    let plan = analyze(&cfg, false);
    assert_eq!(plan.query_count(), 2);
    assert_eq!(plan.merged_queries.len(), 1);
    assert_eq!(plan.merged_queries[0].queries, vec![0, 1]);
    assert!(plan.unrewritten_hit_loads.is_empty(), "{:?}", plan.unrewritten_hit_loads);

    let mut opts = structures_compute_options();
    opts.vgprs = 80;
    opts.target.nvidia_shapes = true;
    let compiled = translate_gfx10_to_spirv(&code, &opts).expect("translate cascaded-PHI");
    assert!(!compiled.uses_bvh64);
    spirv_val(&compiled.words).expect("spirv-val cascaded-PHI");
}

fn post_hit_program() -> Gfx10Asm {
    let mut a = Gfx10Asm::new();
    a.sop2(0x21, 6, 2, iconst(8), None);
    a.sop2(0x0E, 8, 2, 0xFF, Some(0xFFFF_FF00));
    a.sop2(0x0E, 9, 3, 0xFF, Some(0x0000_FFFF));
    a.vop2(0x1A, 1, iconst(8), 0, None);
    a.global_load(0x0E, 2, 1, 0, 0);
    a.global_load(0x0E, 6, 1, 0, 16);

    emit_synthetic_opaque_bvh64_loop(&mut a, 2, 6, 24, 25);
    a
}

fn instance_address(a: &mut Gfx10Asm) {
    a.vop2(0x16, 62, iconst(3), 24, None);
    a.vop1(0x01, 63, iconst(0), None);
    a.vop3(0x2FF, 62, 0, iconst(6), vreg(62), 0, 0);
    a.vop3(0x30F, 64, 106, 8, vreg(62), 0, 0);
    a.vop1(0x01, 65, 9, None);
}

#[track_caller]
fn assert_refused_load(mut a: Gfx10Asm, op: u32, dst: u32, addr: u32, offset: u32) {
    let load = a.pos() * 4;
    a.global_load(op, dst, addr, 0x7D, offset);
    a.global_store(0x1C, 1, dst, 0, 32);
    a.sopp(0x01, 0);
    let code = a.bytes();
    let mut opts = structures_compute_options();
    opts.vgprs = 84;
    let cfg = Cfg::build(&code, false, opts.vgprs).unwrap();
    let plan = analyze(&cfg, false);
    assert!(plan.unrewritten_hit_loads.iter().any(|&(_, at, _)| at == load));
    let id = format!("{:08x}", crate::spirv::program_id(&code));
    let err = translate_gfx10_to_spirv(&code, &opts).unwrap_err();
    assert!(matches!(&err, crate::spirv::SpirvError::Lowering(msg) if msg.contains(&id)), "{err}");
}

#[test]
fn zero_shift_64_copy_preserves_inst_addr_and_validates() {
    let mut a = post_hit_program();

    instance_address(&mut a);
    a.vop3(0x300, 66, 0, iconst(0), vreg(64), 0, 0);
    a.global_load(0x0F, 76, 66, 0x7D, 0); // ObjToWorldRow(0) via zero-shift copy
    a.global_store(0x1C, 1, 76, 0, 32);
    a.sopp(0x01, 0);

    let code = a.bytes();
    let cfg = Cfg::build(&code, false, 84).unwrap();
    let plan = analyze(&cfg, false);
    assert_eq!(plan.query_count(), 1);
    assert!(plan.unrewritten_hit_loads.is_empty(), "{:?}", plan.unrewritten_hit_loads);
    assert!(
        plan.attr_loads.values().any(|al| al.kind == AttrKind::ObjToWorldRow(0)),
        "ObjToWorldRow(0) behind v_lshrrev_b64 ..., 0 must be rewritten"
    );

    let mut opts = structures_compute_options();
    opts.vgprs = 84;
    let compiled = translate_gfx10_to_spirv(&code, &opts).expect("translate zero-shift copy");
    assert!(!compiled.uses_bvh64);
    spirv_val(&compiled.words).expect("spirv-val zero-shift copy");
}

#[test]
fn invalid_instance_offsets_refuse_translation() {
    for (op, dst, offset) in [(0x0c, 70, 96), (0x0e, 76, 0x1ffc)] {
        let mut a = post_hit_program();
        instance_address(&mut a);
        assert_refused_load(a, op, dst, 64, offset);
    }
}

#[test]
fn unhandled_mul_op_on_inst_addr_taints_and_refuses_translation() {
    let mut a = post_hit_program();

    a.vop3(0x169, 64, 0, vreg(24), iconst(3), 0, 0);
    a.vop1(0x01, 65, 9, None);
    assert_refused_load(a, 0x0c, 70, 64, 0);
}

#[test]
fn peeled_lookup_fact_preserves_excluded_arms_at_load() {
    let mut a = post_hit_program();
    a.sop1(0x03, 126, 0xFF, Some(u32::MAX)); // s_mov_b32 exec_lo, -1

    a.vop1(0x01, 64, iconst(42), None);
    a.vop1(0x01, 65, 9, None);
    a.sop1(0x03, 34, 126, None); // s_mov_b32 s34, exec_lo
    a.vop3(0x0D5, 126, 0, iconst(0), vreg(0), 0, 0); // v_cmpx_ne_u32 exec, 0, v0
    let skip_then = a.sopp(0x08, 0); // s_cbranch_execz B_merge

    a.vop2(0x16, 62, iconst(3), 24, None);
    a.vop1(0x01, 63, iconst(0), None);
    a.vop3(0x2FF, 62, 0, iconst(6), vreg(62), 0, 0);
    a.vop3(0x30F, 64, 106, 8, vreg(62), 0, 0);

    let merge = a.pos();
    a.patch_branch(skip_then, merge);
    a.sop2(0x10, 126, 126, 34, None); // s_or_b32 exec_lo, exec_lo, s34

    a.sop1(0x03, 36, 126, None); // s_mov_b32 s36, exec_lo
    a.vop3(0x0D5, 126, 0, iconst(0), vreg(1), 0, 0); // v_cmpx_ne_u32 exec, 0, v1
    a.vop1(0x01, 64, iconst(3), None);
    a.sop2(0x10, 126, 126, 36, None); // s_or_b32 exec_lo, exec_lo, s36

    assert_refused_load(a, 0x0c, 70, 64, 48);
}

#[test]
fn guarded_tainted_phi_arm_with_non_hit_arm_refuses_translation() {
    let mut a = post_hit_program();
    a.sop1(0x03, 126, 0xFF, Some(u32::MAX)); // s_mov_b32 exec_lo, -1

    a.vop1(0x01, 64, 8, None);
    a.vop1(0x01, 65, 9, None);
    a.sop1(0x03, 34, 126, None); // s_mov_b32 s34, exec_lo
    a.vop3(0x0D5, 126, 0, iconst(0), vreg(0), 0, 0); // v_cmpx_ne_u32 exec, 0, v0
    let skip_taint = a.sopp(0x08, 0); // s_cbranch_execz B_merge

    a.vop3(0x169, 64, 0, vreg(24), iconst(3), 0, 0); // v_mul_lo_u32 v64, v24, 3 -> Tainted

    let merge = a.pos();
    a.patch_branch(skip_taint, merge);
    a.sop2(0x10, 126, 126, 34, None); // s_or_b32 exec_lo, exec_lo, s34

    assert_refused_load(a, 0x0c, 70, 64, 0);
}

#[test]
fn peeled_cndmask_with_unknown_nonzero_arm_taints_and_refuses() {
    let mut a = post_hit_program();
    a.sop1(0x03, 126, 0xFF, Some(u32::MAX)); // s_mov_b32 exec_lo, -1

    a.vop1(0x01, 64, vreg(24), None);
    a.sop1(0x03, 36, 126, None); // s_mov_b32 s36, exec_lo
    a.vop3(0x0D5, 126, 0, iconst(0), vreg(1), 0, 0); // v_cmpx_ne_u32 exec, 0, v1
    a.vop1(0x01, 64, iconst(3), None);
    a.sop2(0x10, 126, 126, 36, None); // s_or_b32 exec_lo, exec_lo, s36

    a.vop1(0x01, 60, iconst(42), None);
    a.vop3(0x0C5, 38, 0, iconst(0), vreg(0), 0, 0); // v_cmp_ne_u32 s38, 0, v0
    a.vop3(0x101, 66, 0, vreg(64), vreg(60), 38, 0);
    a.vop1(0x01, 67, 9, None);

    assert_refused_load(a, 0x0c, 70, 66, 0);
}

#[test]
fn peeled_writelane_old_dst_hit_origin_taints_and_refuses() {
    let mut a = post_hit_program();
    a.sop1(0x03, 126, 0xFF, Some(u32::MAX)); // s_mov_b32 exec_lo, -1

    a.vop1(0x01, 66, vreg(24), None);
    a.sop1(0x03, 36, 126, None); // s_mov_b32 s36, exec_lo
    a.vop3(0x0D5, 126, 0, iconst(0), vreg(1), 0, 0); // v_cmpx_ne_u32 exec, 0, v1
    a.vop1(0x01, 66, iconst(3), None);
    a.sop2(0x10, 126, 126, 36, None); // s_or_b32 exec_lo, exec_lo, s36

    a.vop3(0x361, 66, 0, 8, iconst(0), 0, 0); // v_writelane_b32 v66, s8, 0
    a.vop1(0x01, 67, 9, None);

    assert_refused_load(a, 0x0c, 70, 66, 0);
}

fn bindings_of(words: &[u32]) -> Vec<u32> {
    spirv_ops(words).filter_map(|inst| match inst {
        (OP_DECORATE, [_, DEC_BINDING, binding]) => Some(*binding),
        _ => None,
    }).collect()
}

#[test]
fn a_top_level_by_slot_validates_and_binds_bindings_64_and_65() {
    use crate::spirv::indexed_abi::{BINDING_TOP_LEVEL_KEYS, BINDING_TOP_LEVELS};
    use crate::spirv::{Descriptors, TopLevel};
    for (with_callback, wave64) in [(false, false), (true, false), (true, true)] {
        let code = build_synthetic_bvh64_shader(with_callback, wave64);
        let mut opts = ShaderOptions { wave64, ..structures_compute_options() };
        opts.target.descriptors = Descriptors::Indexed;
        let by_address = translate_gfx10_to_spirv(&code, &opts).expect("by title address");
        opts.target.top_level = TopLevel::Slot;
        let by_slot = translate_gfx10_to_spirv(&code, &opts).expect("by slot");
        assert!(!by_slot.uses_bvh64);
        spirv_val(&by_slot.words).expect("a top level by slot must pass spirv-val");
        if !with_callback {
            check_top_level_scan(&by_slot.words);
        }
        let ops = spirv_opcodes(&by_slot.words);
        assert!(ops.contains(&OP_RAY_QUERY_INITIALIZE_KHR));
        assert!(
            !ops.contains(&OP_CONVERT_U_TO_ACCELERATION_STRUCTURE_KHR),
            "no address-to-structure conversion by slot"
        );
        let bound = bindings_of(&by_slot.words);
        assert!(bound.contains(&BINDING_TOP_LEVEL_KEYS) && bound.contains(&BINDING_TOP_LEVELS), "{bound:?}");

        spirv_val(&by_address.words).expect("by title address must pass spirv-val");
        assert!(bindings_of(&by_address.words).iter().all(|&b| b < BINDING_TOP_LEVEL_KEYS));
        assert!(spirv_opcodes(&by_address.words).contains(&OP_CONVERT_U_TO_ACCELERATION_STRUCTURE_KHR));
        opts.target.top_level = TopLevel::TitleAddress;
        let again = translate_gfx10_to_spirv(&code, &opts).expect("by title address again");
        assert_eq!(again.words, by_address.words);
    }
}

fn check_top_level_scan(words: &[u32]) {
    use crate::spirv::indexed_abi::{TOP_LEVEL_HASH_MUL, TOP_LEVEL_PROBE};
    let ins = spirv_insts(words);
    let initialised: std::collections::HashSet<u32> =
        ins.iter().filter(|(op, o)| *op == OP_VARIABLE && o.len() == 4).map(|(_, o)| o[1]).collect();
    let mut found_scan = false;
    for (at, (op, _)) in ins.iter().enumerate() {
        if *op != OP_LOOP_MERGE {
            continue;
        }
        let header = ins[..at].iter().rposition(|(op, _)| *op == OP_LABEL).expect("a header label");
        let entry = ins[..header].iter().rposition(|(op, _)| *op == OP_LABEL).map_or(0, |k| k + 1);
        let stored: std::collections::HashSet<u32> = ins[entry..header]
            .iter()
            .filter(|(op, o)| *op == OP_STORE && initialised.contains(&o[0]))
            .map(|(_, o)| o[0])
            .collect();
        found_scan |= stored.len() >= 3;
    }
    assert!(found_scan, "no loop is entered with its row, found and probe variables stored");

    let consts: Vec<_> = ins.iter().filter(|(op, _)| *op == OP_CONSTANT).map(|(_, o)| *o).collect();
    let (lo, hi) = (TOP_LEVEL_HASH_MUL as u32, (TOP_LEVEL_HASH_MUL >> 32) as u32);
    assert!(consts.iter().any(|o| o.len() == 4 && o[2] == lo && o[3] == hi), "hash multiplier");
    assert!(consts.iter().any(|o| o.len() == 3 && o[2] == TOP_LEVEL_PROBE));
    use crate::spirv::ops::{OP_BITWISE_AND, OP_SELECT, OP_SHIFT_RIGHT_LOGICAL, OP_U_CONVERT};
    let ids = |pred: &dyn Fn(&(u32, &[u32])) -> bool| -> Vec<u32> {
        ins.iter().filter(|i| pred(i)).map(|(_, o)| o[1]).collect()
    };
    let mask = ids(&|(op, o)| *op == OP_CONSTANT && o.len() == 4 && o[2] == 0xffff && o[3] == 0);
    assert!(!mask.is_empty(), "element mask");
    let sixteen = ids(&|(op, o)| *op == OP_CONSTANT && o.len() == 3 && o[2] == 16);
    assert!(
        ins.iter().any(|(op, o)| *op == OP_SHIFT_RIGHT_LOGICAL && sixteen.contains(&o[3])),
        "the key's high bits by a shift of 16"
    );
    let masked = ids(&|(op, o)| *op == OP_BITWISE_AND && (mask.contains(&o[2]) || mask.contains(&o[3])));
    let elements = ids(&|(op, o)| *op == OP_U_CONVERT && masked.contains(&o[2]));
    assert!(
        ins.iter().any(|(op, o)| *op == OP_SELECT && elements.contains(&o[3])),
        "the scan selects the key's element"
    );
}

fn build_looped_synthetic_bvh64_shader() -> Vec<u8> {
    let mut a = Gfx10Asm::new();

    a.sop2(0x21, 6, 2, iconst(8), None); // s_lshr_b64 s[6:7], s[2:3], 8
    a.sop2(0x0E, 8, 2, 0xFF, Some(0xFFFF_FF00));
    a.sop2(0x0E, 9, 3, 0xFF, Some(0x0000_FFFF));

    a.vop2(0x1A, 1, iconst(8), 0, None); // v_lshlrev_b32 v1, 8, v0
    a.global_load(0x0E, 2, 1, 0, 0); // v[2:5] = orig_x, orig_y, orig_z, dir_x
    a.global_load(0x0E, 6, 1, 0, 16); // v[6:9] = dir_y, dir_z, tmax, pad

    a.vop1(0x01, 13, vreg(2), None); // origin.x (carried into outer loop, rewritten at bottom)
    a.vop1(0x01, 14, vreg(3), None); // origin.y
    a.vop1(0x01, 15, vreg(4), None); // origin.z
    a.vop1(0x01, 16, vreg(5), None); // dir.x
    a.vop1(0x01, 17, vreg(6), None); // dir.y
    a.vop1(0x01, 18, vreg(7), None); // dir.z
    a.vop1(0x01, 19, iconst(0), None);
    a.vop1(0x01, 33, iconst(0), None);
    a.vop1(0x01, 34, iconst(0), None);
    a.vop1(0x01, 35, 0xFF, Some(0xFE));
    a.sop1(0x03, 22, iconst(2), None); // s_mov_b32 s22, 2

    let outer_hdr = a.pos();
    a.vop1(0x01, 20, 6, None); // cur_base_lo = s6
    a.vop1(0x01, 21, 7, None); // cur_base_hi = s7
    a.vop1(0x01, 22, iconst(1), None); // cur_node = 1
    a.vop1(0x01, 23, vreg(8), None); // tmax = v8
    a.vop1(0x01, 24, iconst(0), None);
    a.vop1(0x01, 25, iconst(0), None);
    a.vop1(0x01, 26, iconst(0), None);
    a.vop1(0x01, 27, iconst(0), None);
    a.vop1(0x01, 28, 0xFF, Some(0xFF));
    a.vop1(0x01, 29, iconst(0), None);
    a.vop1(0x01, 30, iconst(0), None);
    a.vop1(0x01, 31, iconst(0), None);
    a.vop1(0x01, 32, iconst(0), None);

    let hdr = a.pos();
    a.vop3(0x2FF, 10, 0, iconst(5), vreg(20), 0, 0); // v_lshlrev_b64 v[10:11], 5, v[20:21]
    a.vop3(0x30F, 10, 106, vreg(10), vreg(22), 0, 0); // v_add_co_u32 v10, vcc, v10, v22
    a.vop1(0x01, 12, vreg(23), None); // v12 = tmax
    a.bvh64(40, 10, 2); // image_bvh64_intersect_ray v[40:43], v[10:21], s[0:7]

    a.vop2(0x16, 44, iconst(3), 22, None);
    a.vop3(0x0C2, 10, 0, iconst(6), vreg(44), 0, 0);
    a.vop3(0x101, 30, 0, vreg(30), vreg(22), 10, 0);
    a.vop3(0x101, 31, 0, vreg(22), vreg(31), 10, 0);
    a.global_load(0x0E, 46, 10, 0x7D, 0);
    a.vop3(0x101, 20, 0, vreg(20), vreg(47), 10, 0);
    a.vop3(0x101, 21, 0, vreg(21), vreg(48), 10, 0);
    a.vop1(0x01, 22, vreg(40), None);

    a.vop2(0x1B, 50, 0xFF, 46, Some(0xFF00_0000));
    a.vop2(0x09, 51, iconst(0), 46, None);
    a.vop3(0x371, 52, 0, vreg(51), iconst(3), iconst(0), 0);
    a.vop2(0x1A, 53, iconst(2), 52, None);
    a.vop3(0x14A, 29, 0, iconst(60), vreg(53), vreg(29), 0);

    a.vop1(0x2A, 54, vreg(41), None);
    a.vop2(0x08, 55, vreg(54), 40, None);
    a.vop3(0x149, 56, 0, vreg(29), iconst(2), iconst(2), 0);
    a.vop3(0x004, 12, 0, iconst(0), vreg(55), 0, 0);
    a.vop3(0x001, 14, 0, vreg(55), vreg(23), 0, 0);
    a.vop2(0x08, 57, vreg(54), 42, None);
    a.vop2(0x08, 58, vreg(54), 43, None);
    a.vop3(0x001, 16, 0, iconst(0), vreg(54), 0, 0);
    a.vop3_lit(0x101, 59, 0, 0xFF, vreg(35), 16, 0xFF);
    a.vop2(0x1D, 60, vreg(59), 56, None);

    a.vop1(0x01, 23, vreg(55), None);
    a.vop1(0x01, 24, vreg(30), None);
    a.vop1(0x01, 25, vreg(31), None);
    a.vop1(0x01, 26, vreg(57), None);
    a.vop1(0x01, 27, vreg(58), None);
    a.vop1(0x01, 28, vreg(60), None);

    let latch = a.sopp(0x09, 0); // s_cbranch_execnz hdr
    a.patch_branch(latch, hdr);

    a.global_store(0x1C, 1, 24, 0, 32);
    a.global_store(0x1C, 1, 23, 0, 36);
    // Overwrite origin.x unconditionally for the next outer iteration without reading it here.
    a.vop1(0x01, 13, vreg(23), None);
    a.sop2(0x01, 22, 22, iconst(1), None); // s_sub_u32 s22, s22, 1
    a.sopc(0x07, 22, iconst(0), None); // s_cmp_lg_u32 s22, 0
    let outer_latch = a.sopp(0x05, 0); // s_cbranch_scc1 outer_hdr
    a.patch_branch(outer_latch, outer_hdr);

    a.sopp(0x01, 0); // s_endpgm
    a.bytes()
}

#[test]
fn enclosing_loop_preserves_lifted_ray_query_vgpr_inputs() {
    let code = build_looped_synthetic_bvh64_shader();
    let mut cfg = Cfg::build(&code, false, 112).unwrap();
    let plan = analyze(&cfg, false);
    assert_eq!(plan.query_count(), 1, "inner bvh64 loop must lift");
    let orig_x = match plan.query_list[0].origin_srcs[0] {
        InputSrc::Reg(Reg::V(r)) => r,
        other => panic!("expected VGPR origin_srcs[0], got {other:?}"),
    };
    let q_hdr = plan.query_list[0].header;
    plan.apply_to_cfg(&mut cfg, false);

    let outer_hdr = (0..cfg.blocks.len())
        .find(|&b| cfg.successors(b).contains(&q_hdr))
        .expect("outer loop header precedes lifted ray-query header");
    let exec_in = crate::spirv::execflow::analyze(&cfg, false, false, false, &plan);
    let live_without =
        crate::spirv::execflow::vgpr_live_in(&cfg, &exec_in, false, false, &Plan::default());
    let live_with = crate::spirv::execflow::vgpr_live_in(&cfg, &exec_in, false, false, &plan);
    assert!(
        !live_without[outer_hdr].contains(orig_x),
        "without rq reads, v{orig_x} (origin.x) must look dead at outer loop header B{outer_hdr}"
    );
    assert!(
        live_with[outer_hdr].contains(orig_x),
        "with rq reads, v{orig_x} (origin.x) must stay live at outer loop header B{outer_hdr}"
    );

    for nvidia_shapes in [false, true] {
        let mut opts = structures_compute_options();
        opts.target.nvidia_shapes = nvidia_shapes;
        let compiled = translate_gfx10_to_spirv(&code, &opts)
            .expect("translate looped lifted bvh64 shader");
        spirv_val(&compiled.words).expect("looped lifted bvh64 shader must pass spirv-val");

        let ins = spirv_insts(&compiled.words);
        let defs: HashMap<u32, (u32, &[u32])> = ins
            .iter()
            .filter_map(|(op, o)| match *op {
                OP_UNDEF | OP_LOAD | OP_BITCAST | OP_COMPOSITE_CONSTRUCT if o.len() >= 2 => {
                    Some((o[1], (*op, *o)))
                }
                _ => None,
            })
            .collect();
        let origin_vec = ins
            .iter()
            .find(|(op, _)| *op == OP_RAY_QUERY_INITIALIZE_KHR)
            .and_then(|(_, o)| o.get(4))
            .copied()
            .expect("expected OpRayQueryInitializeKHR");
        let &(op_cc, cc_ops) = defs.get(&origin_vec).expect("origin vec def");
        assert_eq!(op_cc, OP_COMPOSITE_CONSTRUCT);
        let &(op_bc, bc_ops) = defs.get(&cc_ops[2]).expect("origin.x bitcast def");
        assert_eq!(op_bc, OP_BITCAST);
        let &(op_ld, ld_ops) = defs.get(&bc_ops[2]).expect("origin.x load def");
        assert_eq!(op_ld, OP_LOAD);
        let orig_x_var = ld_ops[2];

        let undef_stores = ins
            .iter()
            .filter(|(op, o)| {
                *op == OP_STORE
                    && o.len() >= 2
                    && o[0] == orig_x_var
                    && defs.get(&o[1]).is_some_and(|&(dop, _)| dop == OP_UNDEF)
            })
            .count();
        assert_eq!(
            undef_stores, 0,
            "nvidia_shapes={nvidia_shapes}: clobber_dead_loop_vgprs stored OpUndef into live origin.x var %{orig_x_var}"
        );
    }
}

#[test]
fn execflow_tracks_ray_query_sgpr_writes_and_merge_snapshot_reads() {
    let mut a = Gfx10Asm::new();
    // B0: entered with ALL, so `v_mov_b32 v9, v0` unconditionally kills v9 unless the
    // block-entry merge snapshot reads it first; then narrow EXEC saving original ALL mask in
    // s16, write v3 under narrowed EXEC, and narrow again saving in s18.
    a.vop1(0x01, 9, vreg(0), None); // v_mov_b32 v9, v0
    a.sop1(0x3C, 16, 2, None); // s_and_saveexec_b32 s16, s2
    a.vop1(0x01, 3, vreg(0), None); // v_mov_b32 v3, v0
    a.sop1(0x3C, 18, 4, None); // s_and_saveexec_b32 s18, s4
    let j1 = a.sopp(0x02, 0); // s_branch B1

    // B1: empty lifted ray-query header that clobbers s16 and s18.
    let b1 = a.pos();
    a.patch_branch(j1, b1);
    let j2 = a.sopp(0x02, 0); // s_branch B2

    // B2: restores EXEC from clobbered s18 (reading v3) and clobbered s16.
    let b2 = a.pos();
    a.patch_branch(j2, b2);
    a.sop1(0x03, 126, 18, None); // s_mov_b32 exec_lo, s18
    a.vop2(0x03, 4, vreg(3), 0, None); // v_add_f32 v4, v3, v0
    a.sop1(0x03, 126, 16, None); // s_mov_b32 exec_lo, s16
    let j3 = a.sopp(0x02, 0); // s_branch B3

    // B3: exit block observing EXEC restored from s16.
    let b3 = a.pos();
    a.patch_branch(j3, b3);
    a.sopp(0x01, 0); // s_endpgm

    let code = a.bytes();
    let cfg = Cfg::build(&code, false, 16).unwrap();
    assert_eq!(cfg.blocks.len(), 4);

    let mut plan = Plan::default();
    plan.query_list.push(Query {
        header: 1,
        exit: 2,
        loop_blocks: HashSet::from([1]),
        tlas: TlasVaSrc {
            base_lo: InputSrc::Const(0),
            base_hi: InputSrc::Const(0),
        },
        tlas_desc: None,
        tlas_view: None,
        origin_srcs: [InputSrc::Const(0); 3],
        dir_srcs: [InputSrc::Const(0); 3],
        tmax_src: InputSrc::Const(0),
        active_mask_sgpr: None,
        tmin: TMin::Zero,
        instance_mask: InstanceMask::Const(0xFF),
        const_ray_flags: 0,
        dyn_ray_flags: None,
        callback: None,
        accumulators: Vec::new(),
        live_outs: vec![
            (Reg::S(16), LiveOutKind::CommittedHitSentinel),
            (Reg::S(18), LiveOutKind::CommittedHitSentinel),
        ],
    });
    plan.by_header.insert(1, 0);
    plan.merged_queries.push(MergedQuery {
        inst_reg: 9,
        queries: vec![0],
    });
    plan.merged_by_block.insert(0, vec![0]);

    let no_rq = Plan::default();
    let exec_no = crate::spirv::execflow::analyze(&cfg, false, false, false, &no_rq);
    let exec_rq = crate::spirv::execflow::analyze(&cfg, false, false, false, &plan);
    assert_eq!(
        exec_no[3].exec,
        crate::spirv::execflow::ALL,
        "without rq SGPR writes, s16 appears preserved as ALL"
    );
    assert_eq!(
        exec_rq[3].exec,
        crate::spirv::execflow::UNKNOWN,
        "lifted rq writing s16 must invalidate saved ALL mask before B3"
    );

    let live_no = crate::spirv::execflow::vgpr_live_in(&cfg, &exec_no, false, false, &no_rq);
    let live_rq = crate::spirv::execflow::vgpr_live_in(&cfg, &exec_rq, false, false, &plan);
    assert!(
        !live_no[0].contains(9),
        "without rq merge snapshot, v9 is killed by B0's ALL-exec overwrite"
    );
    assert!(
        live_rq[0].contains(9),
        "merge snapshot at B0 entry must keep v9 live-in before B0's ALL-exec overwrite"
    );
    assert!(
        !live_no[0].contains(3),
        "without rq SGPR write tracking, v3 looks killed by narrowed B0 write"
    );
    assert!(
        live_rq[0].contains(3),
        "lifted rq clobbering saved-EXEC s18 must keep v3 live across narrowed B0 write"
    );
}
