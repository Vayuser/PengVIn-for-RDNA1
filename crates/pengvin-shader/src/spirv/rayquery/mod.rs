
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::gfx10::{Encoding, Fields, Instruction, NULL, Operand};

use super::cfg::{BasicBlock, Cfg, Terminator};

mod attrs;
mod callback;
mod detect;
mod emit;
mod ssa;
#[cfg(test)]
mod tests;
mod walks;

pub use walks::{RayRegs, RayWalk, rayquery_walks};

use attrs::*;
use callback::*;
use detect::*;
use ssa::*;

pub(super) mod ray_flag {
    pub const NONE: u32 = 0x00;
    pub const FORCE_OPAQUE: u32 = 0x01;
    pub const FORCE_NON_OPAQUE: u32 = 0x02;
    pub const ACCEPT_FIRST_HIT_AND_END_SEARCH: u32 = 0x04;
    pub const CULL_BACK_FACING_TRIANGLES: u32 = 0x10;
    pub const CULL_FRONT_FACING_TRIANGLES: u32 = 0x20;
    pub const CULL_OPAQUE: u32 = 0x40;
    pub const CULL_NON_OPAQUE: u32 = 0x80;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputSrc {
    Reg(Reg),
    Const(u32),
}

#[derive(Debug, Clone, Copy)]
enum TMin {
    Zero,
    Reg(Reg),
}

#[derive(Debug, Clone, Copy)]
enum InstanceMask {
    Const(u8),
    Reg(Reg),
    RegShr24(Reg),
}

#[derive(Debug, Clone, Copy)]
struct TlasVaSrc {
    base_lo: InputSrc,
    base_hi: InputSrc,
}

#[derive(Debug, Clone, Copy)]
enum PreboundLane {
    Const(bool),
    CandFrontFace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveOutKind {
    CommittedRayT,
    CommittedHitSentinel,
    CommittedBaryU,
    CommittedBaryV,
    CommittedFrontFace,
    IterOverflowZero,
    Accumulator(usize),
}

#[derive(Debug, Clone)]
struct Accumulator {
    header_reg: Reg,
    next_reg: Reg,
    in_loop_regs: Vec<Reg>,
    out_regs: Vec<Reg>,
}

#[derive(Debug, Clone)]
struct CallbackSubCfg {
    cfg: Cfg,
    orig_block_ids: Vec<usize>,
}

#[derive(Debug, Clone)]
enum CallbackBody {
    Inline {
        orig_block: usize,
        insts: Vec<Instruction>,
    },
    Blocks { sub_cfg: Box<CallbackSubCfg> },
}

#[derive(Debug, Clone, Copy)]
enum CommitDecision {
    Always,
    Never,
    Mask {
        mask_reg: u8,
        at_offset: usize,
        invert: bool,
    },
}

#[derive(Debug, Clone)]
struct Callback {
    body: CallbackBody,
    cand_t_reg: Reg,
    cand_inv_d_reg: Option<Reg>,
    cand_u_reg: Option<Reg>,
    cand_v_reg: Option<Reg>,
    cand_ff_reg: Option<Reg>,
    cand_tri_regs: Vec<Reg>,
    cand_inst_regs: Vec<Reg>,
    cand_flag_regs: Vec<Reg>,
    cand_flag_init: u32,
    committed_t_old_reg: Reg,
    committed_tri_old_reg: Option<Reg>,
    committed_inst_old_reg: Option<Reg>,
    committed_u_old_reg: Option<Reg>,
    committed_v_old_reg: Option<Reg>,
    committed_ff_old_reg: Option<Reg>,
    commit_decision: CommitDecision,
    abort_on_commit: bool,
    prebound_sgpr_masks: Vec<(u8, PreboundLane)>,
    saved_invariants: Vec<Reg>,
    forwarded_regs: Vec<(Reg, Reg)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttrSource {
    Single(usize),
    Merged(usize),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct AttrLoad {
    source: AttrSource,
    candidate: bool,
    kind: AttrKind,
}

#[derive(Debug, Clone)]
struct MergedQuery {
    inst_reg: u8,
    queries: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttrKind {
    InstanceId,
    InstanceContribution,
    InstanceIndex,
    GeometryIndexShl8,
    PrimitiveIndex,
    ObjToWorldRow(u8),
    ConstU32(u32),
    TriVertex(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ViewLoad {
    pub at: usize,
    pub base: u8,
    pub soffset: Option<u8>,
    pub imm: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexFrom {
    Start(u8),
    Lane,
    Word { descriptor: Result<ViewLoad, u8>, offset: Option<i32> },
    Other(&'static str),
}

#[derive(Debug, Clone)]
struct Query {
    header: usize,
    exit: usize,
    loop_blocks: HashSet<usize>,
    tlas: TlasVaSrc,
    tlas_desc: Option<(usize, u8)>,
    tlas_view: Option<(ViewLoad, Vec<IndexFrom>)>,
    origin_srcs: [InputSrc; 3],
    dir_srcs: [InputSrc; 3],
    tmax_src: InputSrc,
    active_mask_sgpr: Option<u8>,
    tmin: TMin,
    instance_mask: InstanceMask,
    const_ray_flags: u32,
    dyn_ray_flags: Option<Reg>,
    callback: Option<Callback>,
    accumulators: Vec<Accumulator>,
    live_outs: Vec<(Reg, LiveOutKind)>,
}

#[derive(Default, Clone)]
pub(crate) struct Plan {
    query_list: Vec<Query>,
    pub(super) by_header: HashMap<usize, usize>,
    dead_sites: HashMap<(usize, usize), u32>,
    pub(super) attr_loads: HashMap<(usize, usize), AttrLoad>,
    merged_queries: Vec<MergedQuery>,
    pub(super) merged_by_block: HashMap<usize, Vec<usize>>,
    pub(crate) unrewritten_hit_loads: Vec<(usize, usize, String)>,
}

impl Plan {
    pub(crate) fn is_active(&self) -> bool {
        !self.query_list.is_empty()
    }

    pub(crate) fn is_query_header(&self, block_id: usize) -> bool {
        self.by_header.contains_key(&block_id)
    }

    pub(crate) fn lifted_bvh_offsets(&self, cfg: &Cfg) -> HashSet<usize> {
        let mut out = HashSet::new();
        for q in &self.query_list {
            for &b in &q.loop_blocks {
                for inst in &cfg.blocks[b].insts {
                    if matches!(
                        inst.name(),
                        Some("image_bvh64_intersect_ray" | "image_bvh_intersect_ray")
                    ) {
                        out.insert(inst.offset);
                    }
                }
            }
        }
        out
    }

    pub(crate) fn tlas_descriptors(&self) -> Vec<Option<(usize, u8)>> {
        self.query_list.iter().map(|q| q.tlas_desc).collect()
    }

    pub(crate) fn tlas_views(&self) -> Vec<Option<(ViewLoad, Vec<IndexFrom>)>> {
        self.query_list.iter().map(|q| q.tlas_view.clone()).collect()
    }

    pub(crate) fn has_any_callback(&self) -> bool {
        self.query_list.iter().any(|q| q.callback.is_some())
    }

    #[cfg(test)]
    pub(crate) fn query_count(&self) -> usize {
        self.query_list.len()
    }

    pub(crate) fn callback_insts(&self) -> impl Iterator<Item = &Instruction> {
        self.query_list.iter().flat_map(|q| {
            q.callback.iter().flat_map(|cb| match &cb.body {
                CallbackBody::Inline { insts, .. } => insts.iter().collect::<Vec<_>>(),
                CallbackBody::Blocks { sub_cfg } => sub_cfg
                    .cfg
                    .blocks
                    .iter()
                    .flat_map(|b| b.insts.iter())
                    .collect::<Vec<_>>(),
            })
        })
    }

    pub(crate) fn written_vgprs(&self, wave64: bool) -> Vec<u8> {
        let mut regs = BTreeSet::new();
        for q in &self.query_list {
            for &(r, _) in &q.live_outs {
                if let Reg::V(v) = r {
                    regs.insert(v);
                }
            }
            for acc in &q.accumulators {
                if let Reg::V(v) = acc.header_reg {
                    regs.insert(v);
                }
                if let Reg::V(v) = acc.next_reg {
                    regs.insert(v);
                }
                for &r in acc.in_loop_regs.iter().chain(acc.out_regs.iter()) {
                    if let Reg::V(v) = r {
                        regs.insert(v);
                    }
                }
            }
        }
        for inst in self.callback_insts() {
            match inst.fields(wave64) {
                Fields::Valu(v) => {
                    if let Some(Operand::Vector { reg, dwords }) = v.dst {
                        for k in 0..dwords {
                            regs.insert(reg.saturating_add(k));
                        }
                    }
                }
                Fields::Flat {
                    dst: Some(Operand::Vector { reg, dwords }),
                    ..
                }
                | Fields::Ds {
                    dst: Some(Operand::Vector { reg, dwords }),
                    ..
                }
                | Fields::Buffer {
                    data: Some(Operand::Vector { reg, dwords }),
                    ..
                } => {
                    for k in 0..dwords {
                        regs.insert(reg.saturating_add(k));
                    }
                }
                Fields::Image {
                    data: Operand::Vector { reg, dwords },
                    ..
                } => {
                    for k in 0..dwords {
                        regs.insert(reg.saturating_add(k));
                    }
                }
                _ => {}
            }
        }
        regs.into_iter().collect()
    }

    pub(crate) fn collect_block_reads(
        &self,
        block_id: usize,
        wave64: bool,
        sgpr: &mut [bool; 128],
        vgpr: &mut [bool; 256],
        scc: &mut bool,
    ) {
        let mark_reg =
            |r: Reg, sgpr: &mut [bool; 128], vgpr: &mut [bool; 256], scc: &mut bool| match r {
                Reg::S(c) => {
                    if (c as usize) < 128 {
                        sgpr[c as usize] = true;
                    }
                }
                Reg::V(v) => {
                    vgpr[v as usize] = true;
                }
                Reg::Scc => {
                    *scc = true;
                }
            };
        let mark_input =
            |src: InputSrc, sgpr: &mut [bool; 128], vgpr: &mut [bool; 256], scc: &mut bool| {
                if let InputSrc::Reg(r) = src {
                    mark_reg(r, sgpr, vgpr, scc);
                }
            };

        if let Some(&qidx) = self.by_header.get(&block_id) {
            let q = &self.query_list[qidx];
            sgpr[126] = true;
            if wave64 {
                sgpr[127] = true;
            }
            mark_input(q.tlas.base_lo, sgpr, vgpr, scc);
            mark_input(q.tlas.base_hi, sgpr, vgpr, scc);
            for src in q.origin_srcs {
                mark_input(src, sgpr, vgpr, scc);
            }
            for src in q.dir_srcs {
                mark_input(src, sgpr, vgpr, scc);
            }
            mark_input(q.tmax_src, sgpr, vgpr, scc);
            if let TMin::Reg(r) = q.tmin {
                mark_reg(r, sgpr, vgpr, scc);
            }
            match q.instance_mask {
                InstanceMask::Const(_) => {}
                InstanceMask::Reg(r) | InstanceMask::RegShr24(r) => mark_reg(r, sgpr, vgpr, scc),
            }
            if let Some(r) = q.dyn_ray_flags {
                mark_reg(r, sgpr, vgpr, scc);
            }
            if let Some(sr) = q.active_mask_sgpr {
                if (sr as usize) < 128 {
                    sgpr[sr as usize] = true;
                }
                if wave64 && (sr.saturating_add(1) as usize) < 128 {
                    sgpr[sr.saturating_add(1) as usize] = true;
                }
            }
            for acc in &q.accumulators {
                mark_reg(acc.header_reg, sgpr, vgpr, scc);
                mark_reg(acc.next_reg, sgpr, vgpr, scc);
            }
            if let Some(cb) = &q.callback {
                for &r in &cb.saved_invariants {
                    mark_reg(r, sgpr, vgpr, scc);
                }
                for &(_, src_r) in &cb.forwarded_regs {
                    mark_reg(src_r, sgpr, vgpr, scc);
                }
                if let CommitDecision::Mask { mask_reg, .. } = cb.commit_decision {
                    if (mask_reg as usize) < 128 {
                        sgpr[mask_reg as usize] = true;
                    }
                    if wave64 && (mask_reg.saturating_add(1) as usize) < 128 {
                        sgpr[mask_reg.saturating_add(1) as usize] = true;
                    }
                }
                let scan_inst = |inst: &Instruction,
                                 sgpr: &mut [bool; 128],
                                 vgpr: &mut [bool; 256],
                                 scc: &mut bool| {
                    let name = inst.name().unwrap_or("");
                    let fields = inst.fields(wave64);
                    let mut sw = [false; 128];
                    let (sr, _) =
                        super::cfg::collect_liveness_rw(inst, &fields, name, wave64, sgpr, &mut sw);
                    *scc |= sr;
                    let mut vk = [false; 256];
                    super::cfg::collect_vgpr_liveness_rw(inst, &fields, name, false, vgpr, &mut vk);
                };
                match &cb.body {
                    CallbackBody::Inline { insts, .. } => {
                        for inst in insts {
                            scan_inst(inst, sgpr, vgpr, scc);
                        }
                    }
                    CallbackBody::Blocks { sub_cfg } => {
                        for blk in &sub_cfg.cfg.blocks {
                            for inst in &blk.insts {
                                scan_inst(inst, sgpr, vgpr, scc);
                            }
                            if let Terminator::Branch { cond_op, .. } = blk.term {
                                match cond_op {
                                    "s_cbranch_scc0" | "s_cbranch_scc1" => *scc = true,
                                    "s_cbranch_vccz" | "s_cbranch_vccnz" => {
                                        sgpr[106] = true;
                                        if wave64 {
                                            sgpr[107] = true;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(midxs) = self.merged_by_block.get(&block_id) {
            for &midx in midxs {
                let r = self.merged_queries[midx].inst_reg;
                vgpr[r as usize] = true;
            }
        }
    }

    pub(crate) fn collect_block_sgpr_writes(
        &self,
        block_id: usize,
        wave64: bool,
        written: &mut [bool; 128],
    ) {
        let Some(&qidx) = self.by_header.get(&block_id) else {
            return;
        };
        let q = &self.query_list[qidx];
        let mark_reg = |r: Reg, written: &mut [bool; 128]| {
            if let Reg::S(c) = r
                && usize::from(c) < 106
            {
                written[usize::from(c)] = true;
            }
        };
        let mark_mask = |sr: u8, written: &mut [bool; 128]| {
            if usize::from(sr) < 106 {
                written[usize::from(sr)] = true;
            }
            if wave64 && usize::from(sr.saturating_add(1)) < 106 {
                written[usize::from(sr.saturating_add(1))] = true;
            }
        };
        for &(r, _) in &q.live_outs {
            mark_reg(r, written);
        }
        for acc in &q.accumulators {
            mark_reg(acc.header_reg, written);
            for &r in acc.in_loop_regs.iter().chain(acc.out_regs.iter()) {
                mark_reg(r, written);
            }
        }
        if let Some(cb) = &q.callback {
            for &(sr, _) in &cb.prebound_sgpr_masks {
                mark_mask(sr, written);
            }
            for &(dst_r, _) in &cb.forwarded_regs {
                mark_reg(dst_r, written);
            }
            mark_reg(cb.cand_t_reg, written);
            mark_reg(cb.committed_t_old_reg, written);
            for r in [
                cb.cand_inv_d_reg,
                cb.cand_u_reg,
                cb.cand_v_reg,
                cb.cand_ff_reg,
                cb.committed_tri_old_reg,
                cb.committed_inst_old_reg,
                cb.committed_u_old_reg,
                cb.committed_v_old_reg,
                cb.committed_ff_old_reg,
            ]
            .into_iter()
            .flatten()
            {
                mark_reg(r, written);
            }
            for &r in cb
                .cand_tri_regs
                .iter()
                .chain(cb.cand_inst_regs.iter())
                .chain(cb.cand_flag_regs.iter())
            {
                mark_reg(r, written);
            }
            let scan_inst = |inst: &Instruction, written: &mut [bool; 128]| {
                let name = inst.name().unwrap_or("");
                let fields = inst.fields(wave64);
                let mut sr = [false; 128];
                let mut sw = [false; 128];
                super::cfg::collect_sgpr_rw(&fields, name, &mut sr, &mut sw);
                for c in 0..106 {
                    written[c] |= sw[c];
                }
            };
            match &cb.body {
                CallbackBody::Inline { insts, .. } => {
                    for inst in insts {
                        scan_inst(inst, written);
                    }
                }
                CallbackBody::Blocks { sub_cfg } => {
                    for blk in &sub_cfg.cfg.blocks {
                        for inst in &blk.insts {
                            scan_inst(inst, written);
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn apply_to_cfg(&self, cfg: &mut Cfg, wave64: bool) {
        if !self.is_active() {
            return;
        }

        for q in &self.query_list {
            cfg.blocks[q.header].insts.clear();
            cfg.blocks[q.header].term = Terminator::Jump(q.exit);
            for &b in &q.loop_blocks {
                if b != q.header {
                    cfg.blocks[b].insts.clear();
                    cfg.blocks[b].term = Terminator::End;
                }
            }
        }

        for (b, blk) in cfg.blocks.iter_mut().enumerate() {
            for inst in &mut blk.insts {
                if let Some(&stub_val) = self.dead_sites.get(&(b, inst.offset)) {
                    *inst = make_stub_inst(inst, stub_val, wave64);
                }
            }
        }

        let n = cfg.blocks.len();
        let mut reachable = vec![false; n];
        if n > 0 {
            let mut stack = vec![0usize];
            reachable[0] = true;
            while let Some(u) = stack.pop() {
                for v in cfg.successors(u) {
                    if v < n && !reachable[v] {
                        reachable[v] = true;
                        stack.push(v);
                    }
                }
            }
        }
        for b in 0..n {
            if !reachable[b] {
                cfg.blocks[b].insts.clear();
                cfg.blocks[b].term = Terminator::End;
            }
        }

        let mut uses_lds = false;
        let mut uses_scratch = false;
        let mut uses_dynamic_vgprs = false;
        let mut modifies_exec = self.has_any_callback();

        let mut scan_inst = |inst: &Instruction| {
            let name = inst.name().unwrap_or("");
            let fields = inst.fields(wave64);
            match inst.encoding {
                Encoding::Ds => {
                    if !matches!(
                        name,
                        "ds_bpermute_b32"
                            | "ds_permute_b32"
                            | "ds_swizzle_b32"
                            | "ds_append"
                            | "ds_consume"
                            | "ds_nop"
                    ) {
                        uses_lds = true;
                    }
                }
                Encoding::Scratch => {
                    uses_scratch = true;
                }
                Encoding::Mubuf | Encoding::Mtbuf | Encoding::Flat | Encoding::Global => {
                    if matches!(
                        fields,
                        Fields::Buffer { lds: true, .. } | Fields::Flat { lds: true, .. }
                    ) {
                        uses_lds = true;
                    }
                }
                _ => {}
            }
            if name.starts_with("v_movrel") || name.starts_with("v_swaprel") {
                uses_dynamic_vgprs = true;
            }
            if name.starts_with("v_cmpx_")
                || name.contains("saveexec")
                || name.contains("wrexec")
            {
                modifies_exec = true;
            }
            if let Fields::Sop {
                dst: Some(Operand::Scalar { code, .. }),
                ..
            } = fields
                && (code == EXEC || (wave64 && code == EXEC + 1))
            {
                modifies_exec = true;
            }
        };

        for (b, blk) in cfg.blocks.iter().enumerate() {
            if !reachable[b] {
                continue;
            }
            for inst in &blk.insts {
                scan_inst(inst);
            }
        }
        for inst in self.callback_insts() {
            scan_inst(inst);
        }

        cfg.uses_lds = uses_lds;
        cfg.uses_scratch = uses_scratch;
        cfg.uses_dynamic_vgprs = uses_dynamic_vgprs;
        cfg.modifies_exec = modifies_exec;
    }
}

fn make_stub_inst(orig: &Instruction, val: u32, wave64: bool) -> Instruction {
    let nop = || Instruction::new(orig.offset, Encoding::Sopp, 0x00, vec![0xBF80_0000]);
    let inline_src = |k: u32| -> Option<u32> {
        if k <= 64 {
            Some(128 + k)
        } else {
            None
        }
    };
    let name = orig.name().unwrap_or("");
    let fields = orig.fields(wave64);
    match fields {
        Fields::Smem {
            data: Some(Operand::Scalar { code, dwords }),
            ..
        } if !name.contains("store") && code != NULL && code < 106 && dwords == 1 => {
            if let Some(src) = inline_src(val) {
                let w0 = 0xBE80_0000 | (u32::from(code) << 16) | (0x03 << 8) | src;
                Instruction::new(orig.offset, Encoding::Sop1, 0x03, vec![w0])
            } else {
                let w0 = 0xBE80_0000 | (u32::from(code) << 16) | (0x03 << 8) | 0xFF;
                Instruction::new(orig.offset, Encoding::Sop1, 0x03, vec![w0, val])
            }
        }
        Fields::Flat {
            dst: Some(Operand::Vector { reg, dwords: 1 }),
            ..
        } => {
            if let Some(src) = inline_src(val) {
                let w0 = 0x7E00_0000 | (u32::from(reg) << 17) | (0x01 << 9) | src;
                Instruction::new(orig.offset, Encoding::Vop1, 0x01, vec![w0])
            } else {
                let w0 = 0x7E00_0000 | (u32::from(reg) << 17) | (0x01 << 9) | 0xFF;
                Instruction::new(orig.offset, Encoding::Vop1, 0x01, vec![w0, val])
            }
        }
        _ => nop(),
    }
}

pub(crate) fn analyze(cfg: &Cfg, wave64: bool) -> Plan {
    let mut plan = Plan::default();

    let has_bvh = cfg.blocks.iter().any(|b| {
        b.insts.iter().any(|i| {
            matches!(
                i.name(),
                Some("image_bvh64_intersect_ray" | "image_bvh_intersect_ray")
            )
        })
    });
    if !has_bvh {
        return plan;
    }

    let ir = SsaProg::build(cfg, wave64);
    let ex = ExecInfo::analyze(&ir);
    let mut meets = Meets::default();

    let mut bvh64_sites: Vec<Site> = Vec::new();
    let mut bvh32_sites: Vec<Site> = Vec::new();
    let mut all_global_loads: Vec<Site> = Vec::new();
    for &b in &ir.rpo_order {
        for (i, inst) in ir.blocks[b].insts.iter().enumerate() {
            match inst.name() {
                "image_bvh64_intersect_ray" => bvh64_sites.push((b, i)),
                "image_bvh_intersect_ray" => bvh32_sites.push((b, i)),
                n if n.starts_with("global_load_") => all_global_loads.push((b, i)),
                _ => {}
            }
        }
    }

    let mut candidates: Vec<LoopCandidate> = Vec::new();
    let mut claimed_blocks: HashSet<usize> = HashSet::new();

    for bvh_site in bvh64_sites {
        if let Ok(cand) = analyze_bvh64_structure(cfg, &ir, &ex, bvh_site, &claimed_blocks) {
            claimed_blocks.extend(cand.loop_blocks.iter().copied());
            candidates.push(cand);
        }
    }

    let mut bvh32_outer_candidates: Vec<(Site, usize, HashSet<usize>)> = Vec::new();
    for bvh_site in bvh32_sites {
        if let Some((h, body)) = ir.innermost_loop_containing(bvh_site.0) {
            let cnt = body
                .iter()
                .flat_map(|&b| ir.blocks[b].insts.iter())
                .filter(|i| i.name().starts_with("image_bvh"))
                .count();
            if cnt == 2 {
                bvh32_outer_candidates.push((bvh_site, h, body));
            }
        }
    }
    for (outer_bvh, outer_header, outer_blocks) in bvh32_outer_candidates {
        if let Ok(cand) = analyze_bvh32_structure(
            cfg,
            &ir,
            &ex,
            outer_bvh,
            outer_header,
            outer_blocks,
            &claimed_blocks,
        ) {
            claimed_blocks.extend(cand.loop_blocks.iter().copied());
            candidates.push(cand);
        }
    }

    let mut active: Vec<bool> = vec![true; candidates.len()];
    let mut final_results: Vec<Option<FinalizedCandidate>> =
        (0..candidates.len()).map(|_| None).collect();

    let cand_meta: Vec<(Vec<usize>, Vec<(Value, usize)>)> = candidates
        .iter()
        .map(|other| {
            let cb_blocks: HashSet<usize> = match &other.tri_info.callback {
                Some(cb) => match &cb.kind {
                    RawCallbackKind::Blocks { blocks, .. } => blocks.iter().copied().collect(),
                    RawCallbackKind::Inline { .. } => HashSet::new(),
                },
                None => HashSet::new(),
            };
            let non_cb_blocks: Vec<usize> = other
                .loop_blocks
                .iter()
                .copied()
                .filter(|b| !cb_blocks.contains(b))
                .collect();
            let mut seeds: Vec<(Value, usize)> = Vec::new();
            let seed_input = |out: &mut Vec<(Value, usize)>, v: Value| {
                if ir.def_phi.get(&v).is_some_and(|&(b, _)| b == other.header) {
                    if let Some(ev) = ir.header_phi_entry_val(v, &other.loop_blocks) {
                        out.push((ev, other.header));
                    } else {
                        for &ep in &other.entry_preds {
                            if let Some(pos) = ir.blocks[other.header]
                                .preds
                                .iter()
                                .position(|&x| x == ep)
                                && let Some(&(_, pi)) = ir.def_phi.get(&v)
                            {
                                out.push((ir.blocks[other.header].phis[pi].args[pos], ep));
                            }
                        }
                    }
                } else {
                    out.push((v, other.header));
                }
            };
            for c in 0..3 {
                seed_input(&mut seeds, other.origin_vals[c]);
                seed_input(&mut seeds, other.dir_vals[c]);
            }
            seed_input(&mut seeds, other.tmax_val);
            if let Some(v) = other.tlas_info.base_lo_val {
                seed_input(&mut seeds, v);
            }
            if let Some(v) = other.tlas_info.base_hi_val {
                seed_input(&mut seeds, v);
            }
            if let RawTMin::Value(v) = other.tri_info.tmin {
                seeds.push((v, other.header));
            }
            match other.inst_block_info.mask {
                RawInstanceMask::Const(_) => {}
                RawInstanceMask::Value(v) | RawInstanceMask::ValueShr24(v) => {
                    seeds.push((v, other.header));
                }
            }
            if let Some(df) = other.inst_block_info.dyn_ray_flags {
                seeds.push((df, other.header));
            }
            if let Some(cb) = &other.tri_info.callback {
                let cb_sites_set: HashSet<Site> =
                    raw_callback_sites(&ir, cb).into_iter().collect();
                for phi in &ir.blocks[other.header].phis {
                    if matches!(phi.reg, Reg::V(_))
                        && other.tri_info.flags_phi != Some(phi.value)
                    {
                        let expanded =
                            expand_forward_in_loop(&ir, phi.value, other.header, &other.loop_blocks);
                        let explicitly_read_in_cb = expanded.iter().any(|&v| {
                            ir.inst_uses
                                .get(&v)
                                .is_some_and(|us| us.iter().any(|u| cb_sites_set.contains(u)))
                        });
                        if explicitly_read_in_cb {
                            seed_input(&mut seeds, phi.value);
                        }
                    }
                }
                for &(_, src_v) in &cb.forwarded_in_loop_vals {
                    seed_input(&mut seeds, src_v);
                }
            }
            if other.active_mask.is_some() {
                for hp in [
                    other.tri_info.hit_tri_phi,
                    other.tri_info.hit_inst_phi,
                    other.tri_info.hit_u_phi,
                    other.tri_info.hit_v_phi,
                    other.tri_info.hit_ff_phi,
                ]
                .into_iter()
                .flatten()
                {
                    seed_input(&mut seeds, hp);
                }
            }
            (non_cb_blocks, seeds)
        })
        .collect();

    loop {
        let mut dropped_any = false;
        for idx in 0..candidates.len() {
            if !active[idx] {
                continue;
            }
            let mut other_skipped: HashSet<usize> = HashSet::new();
            let mut other_dead_sites: HashSet<Site> = HashSet::new();
            let mut other_seeds: Vec<(Value, usize)> = Vec::new();
            for (j, other) in candidates.iter().enumerate() {
                if j == idx || !active[j] {
                    continue;
                }
                let (ref non_cb_blocks, ref seeds) = cand_meta[j];
                other_skipped.extend(non_cb_blocks.iter().copied());
                other_dead_sites.extend(other.bvh32_preloop_dead.iter().copied());
                other_seeds.extend_from_slice(seeds);
            }

            match finalize_candidate(
                &ir,
                &ex,
                &candidates[idx],
                &other_skipped,
                &other_dead_sites,
                &other_seeds,
                &all_global_loads,
                &mut meets,
            ) {
                Ok(fin) => {
                    final_results[idx] = Some(fin);
                }
                Err(_) => {
                    active[idx] = false;
                    final_results[idx] = None;
                    dropped_any = true;
                }
            }
        }
        if !dropped_any {
            break;
        }
    }

    let mut all_lifted_blocks: HashSet<usize> = HashSet::new();
    let mut surviving_bvh32: Vec<(usize, Option<Site>, Vec<Value>)> = Vec::new();
    let mut surviving_meta: Vec<SurvivingMeta> = Vec::new();
    let mut raw_dead_sites: HashMap<Site, u32> = HashMap::new();
    let mut raw_attr_loads: HashMap<Site, AttrLoad> = HashMap::new();

    for (idx, cand) in candidates.into_iter().enumerate() {
        let Some(fin) = final_results[idx].take() else {
            continue;
        };

        let qidx = plan.query_list.len();
        all_lifted_blocks.extend(cand.loop_blocks.iter().copied());
        if cand.is_bvh32 {
            surviving_bvh32.push((cand.header, cand.tlas_root_load, cand.bvh32_preloop_regs));
        }

        let input_src = |v: Value| -> InputSrc {
            if let Some(k) = ir.const_val(v)
                && !ir.def_phi.contains_key(&v)
            {
                InputSrc::Const(k)
            } else {
                InputSrc::Reg(ir.val_reg(v))
            }
        };

        let origin_srcs = [
            input_src(cand.origin_vals[0]),
            input_src(cand.origin_vals[1]),
            input_src(cand.origin_vals[2]),
        ];
        let dir_srcs = [
            input_src(cand.dir_vals[0]),
            input_src(cand.dir_vals[1]),
            input_src(cand.dir_vals[2]),
        ];
        let tmax_src = input_src(cand.tmax_val);

        let tlas = TlasVaSrc {
            base_lo: match cand.tlas_info.base_lo_val {
                Some(v) => input_src(v),
                None => InputSrc::Const(0),
            },
            base_hi: match cand.tlas_info.base_hi_val {
                Some(v) => input_src(v),
                None => InputSrc::Const(0),
            },
        };

        let active_mask_sgpr = cand.active_mask.and_then(|v| match ir.val_reg(v) {
            Reg::S(c) => Some(c),
            _ => None,
        });

        let tmin = match cand.tri_info.tmin {
            RawTMin::Zero => TMin::Zero,
            RawTMin::Value(v) => TMin::Reg(ir.val_reg(v)),
        };

        let instance_mask = match cand.inst_block_info.mask {
            RawInstanceMask::Const(m) => InstanceMask::Const(m),
            RawInstanceMask::Value(v) => InstanceMask::Reg(ir.val_reg(v)),
            RawInstanceMask::ValueShr24(v) => InstanceMask::RegShr24(ir.val_reg(v)),
        };

        let dyn_ray_flags = cand.inst_block_info.dyn_ray_flags.map(|v| ir.val_reg(v));

        let accumulators: Vec<Accumulator> = fin
            .accumulators
            .iter()
            .map(|a| {
                let mut in_loop_regs: Vec<Reg> = a
                    .in_loop_vals
                    .iter()
                    .map(|&v| ir.val_reg(v))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let hdr_reg = ir.val_reg(a.header_phi);
                in_loop_regs.retain(|&r| r != hdr_reg);
                let out_regs: Vec<Reg> = a
                    .out_vals
                    .iter()
                    .map(|&v| ir.val_reg(v))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                Accumulator {
                    header_reg: hdr_reg,
                    next_reg: ir.val_reg(a.next_val),
                    in_loop_regs,
                    out_regs,
                }
            })
            .collect();

        let callback = cand
            .tri_info
            .callback
            .map(|rcb| lower_raw_callback(cfg, &ir, &rcb, &cand.loop_blocks, &accumulators));

        let mut live_outs: Vec<(Reg, LiveOutKind)> = Vec::new();
        for &(val, kind) in &fin.live_outs {
            let reg = ir.val_reg(val);
            if !live_outs.contains(&(reg, kind)) {
                live_outs.push((reg, kind));
            }
        }

        let query = Query {
            header: cand.header,
            exit: cand.exit,
            loop_blocks: cand.loop_blocks,
            tlas,
            tlas_desc: cand.tlas_info.desc_at,
            tlas_view: cand.tlas_info.view,
            origin_srcs,
            dir_srcs,
            tmax_src,
            active_mask_sgpr,
            tmin,
            instance_mask,
            const_ray_flags: cand.const_ray_flags,
            dyn_ray_flags,
            callback,
            accumulators,
            live_outs,
        };

        plan.by_header.insert(query.header, qidx);
        for (site, val) in fin.dead_sites {
            raw_dead_sites.insert(site, val);
        }
        for (site, mut al) in fin.attr_loads {
            al.source = AttrSource::Single(qidx);
            raw_attr_loads.insert(site, al);
        }
        surviving_meta.push(SurvivingMeta {
            tlas_shr8_lo_vals: cand.tlas_info.tlas_shr8_lo_vals,
            tlas_lo_vals: cand.tlas_info.tlas_lo_vals,
            committed_inst_vals: fin.committed_inst_vals,
            committed_tri_vals: fin.committed_tri_vals,
        });
        plan.query_list.push(query);
    }

    if !surviving_meta.is_empty() {
        plan.unrewritten_hit_loads = resolve_post_loop_attr_loads(
            &ir,
            &ex,
            &surviving_meta,
            &all_lifted_blocks,
            &mut plan,
            &mut raw_dead_sites,
            &mut raw_attr_loads,
            &mut meets,
        );
    }

    for (_hdr, root_load, preloop_regs) in surviving_bvh32 {
        if let Some(rl) = root_load {
            raw_dead_sites.insert(rl, 1);
        }
        collect_dead_preloop_bvh32_sites(&ir, &preloop_regs, &all_lifted_blocks, &mut raw_dead_sites);
    }

    for (site, val) in raw_dead_sites {
        let off = ir.inst(site).offset;
        plan.dead_sites.insert((site.0, off), val);
    }
    for (site, al) in raw_attr_loads {
        let off = ir.inst(site).offset;
        plan.attr_loads.insert((site.0, off), al);
    }

    for q in &mut plan.query_list {
        let Some(cb) = &mut q.callback else {
            continue;
        };
        match &mut cb.body {
            CallbackBody::Inline { orig_block, insts } => {
                for inst in insts.iter_mut() {
                    let key = (*orig_block, inst.offset);
                    if !plan.attr_loads.contains_key(&key)
                        && let Some(&stub_val) = plan.dead_sites.get(&key)
                    {
                        *inst = make_stub_inst(inst, stub_val, wave64);
                    }
                }
            }
            CallbackBody::Blocks { sub_cfg } => {
                for (sub_b, blk) in sub_cfg.cfg.blocks.iter_mut().enumerate() {
                    let orig_b = sub_cfg.orig_block_ids[sub_b];
                    for inst in &mut blk.insts {
                        let key = (orig_b, inst.offset);
                        if !plan.attr_loads.contains_key(&key)
                            && let Some(&stub_val) = plan.dead_sites.get(&key)
                        {
                            *inst = make_stub_inst(inst, stub_val, wave64);
                        }
                    }
                }
            }
        }
    }

    plan
}

fn lower_raw_callback(
    cfg: &Cfg,
    ir: &SsaProg,
    rcb: &RawCallback,
    loop_blocks: &HashSet<usize>,
    accumulators: &[Accumulator],
) -> Callback {
    let cb_sites = raw_callback_sites(ir, rcb);

    let body = match &rcb.kind {
        RawCallbackKind::Inline { block, start, end } => CallbackBody::Inline {
            orig_block: *block,
            insts: cfg.blocks[*block].insts[*start..*end].to_vec(),
        },
        RawCallbackKind::Blocks {
            blocks,
            merge_block,
        } => {
            let sub_cfg = build_callback_sub_cfg(cfg, blocks, *merge_block);
            CallbackBody::Blocks {
                sub_cfg: Box::new(sub_cfg),
            }
        }
    };

    let dedup_regs = |vals: &[Value]| -> Vec<Reg> {
        vals.iter()
            .map(|&v| ir.val_reg(v))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };

    let cand_t_reg = ir.val_reg(rcb.cand_t);
    let cand_inv_d_reg = rcb.cand_inv_d.map(|v| ir.val_reg(v));
    let cand_u_reg = rcb.cand_u.map(|v| ir.val_reg(v));
    let cand_v_reg = rcb.cand_v.map(|v| ir.val_reg(v));
    let cand_ff_reg = rcb.cand_ff.map(|v| ir.val_reg(v));
    let cand_tri_regs = dedup_regs(&rcb.cand_tris);
    let cand_inst_regs = dedup_regs(&rcb.cand_insts);
    let cand_flag_regs = dedup_regs(&rcb.cand_flags);
    let committed_t_old_reg = ir.val_reg(rcb.committed_t_old);
    let committed_tri_old_reg = rcb.committed_tri_old.map(|v| ir.val_reg(v));
    let committed_inst_old_reg = rcb.committed_inst_old.map(|v| ir.val_reg(v));
    let committed_u_old_reg = rcb.committed_u_old.map(|v| ir.val_reg(v));
    let committed_v_old_reg = rcb.committed_v_old.map(|v| ir.val_reg(v));
    let committed_ff_old_reg = rcb.committed_ff_old.map(|v| ir.val_reg(v));

    let prebound_sgpr_masks: Vec<(u8, PreboundLane)> = rcb
        .prebound_lanes
        .iter()
        .filter_map(|&(lv, kind)| match ir.val_reg(lv) {
            Reg::S(c) if c != EXEC && c != EXEC + 1 => Some((c, kind)),
            _ => None,
        })
        .collect();

    let forwarded_regs: Vec<(Reg, Reg)> = rcb
        .forwarded_in_loop_vals
        .iter()
        .map(|&(dst_v, src_v)| (ir.val_reg(dst_v), ir.val_reg(src_v)))
        .filter(|(d, s)| d != s)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let mut written_in_cb: HashSet<Reg> = HashSet::new();
    for &site in &cb_sites {
        for &(r, _) in &ir.inst(site).writes {
            if !matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1) && r != Reg::Scc {
                written_in_cb.insert(r);
            }
        }
    }
    written_in_cb.insert(cand_t_reg);
    written_in_cb.insert(committed_t_old_reg);
    for r in [
        cand_inv_d_reg,
        cand_u_reg,
        cand_v_reg,
        cand_ff_reg,
        committed_tri_old_reg,
        committed_inst_old_reg,
        committed_u_old_reg,
        committed_v_old_reg,
        committed_ff_old_reg,
    ]
    .into_iter()
    .flatten()
    {
        written_in_cb.insert(r);
    }
    written_in_cb.extend(cand_tri_regs.iter().copied());
    written_in_cb.extend(cand_inst_regs.iter().copied());
    written_in_cb.extend(cand_flag_regs.iter().copied());
    for &(c, _) in &prebound_sgpr_masks {
        written_in_cb.insert(Reg::S(c));
        if ir.wave64 {
            written_in_cb.insert(Reg::S(c.saturating_add(1)));
        }
    }
    for &(d, _) in &forwarded_regs {
        written_in_cb.insert(d);
    }

    let acc_regs: HashSet<Reg> = accumulators
        .iter()
        .flat_map(|a| {
            std::iter::once(a.header_reg)
                .chain(a.in_loop_regs.iter().copied())
                .chain(std::iter::once(a.next_reg))
        })
        .collect();

    let mut saved_invariants_set: BTreeSet<Reg> = BTreeSet::new();
    for &site in &cb_sites {
        for &(r, rv) in &ir.inst(site).reads {
            if matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1)
                || r == Reg::Scc
                || acc_regs.contains(&r)
            {
                continue;
            }
            let defined_before_loop = !ir
                .def_block
                .get(&rv)
                .is_some_and(|b| loop_blocks.contains(b));
            if defined_before_loop && written_in_cb.contains(&r) {
                saved_invariants_set.insert(r);
            }
        }
    }

    let commit_decision = match rcb.commit_decision {
        RawCommitDecision::Always => CommitDecision::Always,
        RawCommitDecision::Never => CommitDecision::Never,
        RawCommitDecision::Mask {
            mask_val,
            site,
            invert,
        } => match ir.val_reg(mask_val) {
            Reg::S(c) => CommitDecision::Mask {
                mask_reg: c,
                at_offset: ir.inst(site).offset,
                invert,
            },
            _ => CommitDecision::Never,
        },
    };

    Callback {
        body,
        cand_t_reg,
        cand_inv_d_reg,
        cand_u_reg,
        cand_v_reg,
        cand_ff_reg,
        cand_tri_regs,
        cand_inst_regs,
        cand_flag_regs,
        cand_flag_init: rcb.cand_flag_init,
        committed_t_old_reg,
        committed_tri_old_reg,
        committed_inst_old_reg,
        committed_u_old_reg,
        committed_v_old_reg,
        committed_ff_old_reg,
        commit_decision,
        abort_on_commit: rcb.abort_on_commit,
        prebound_sgpr_masks,
        saved_invariants: saved_invariants_set.into_iter().collect(),
        forwarded_regs,
    }
}

fn build_callback_sub_cfg(cfg: &Cfg, blocks: &[usize], merge_block: usize) -> CallbackSubCfg {
    let mut id_map: HashMap<usize, usize> = HashMap::with_capacity(blocks.len());
    for (new_id, &orig_id) in blocks.iter().enumerate() {
        id_map.insert(orig_id, new_id);
    }
    let map_target = |t: usize| -> Option<usize> {
        if t == merge_block {
            None
        } else {
            id_map.get(&t).copied()
        }
    };
    let mut sub_blocks = Vec::with_capacity(blocks.len());
    let mut offset_to_block = HashMap::with_capacity(blocks.len());
    for (new_id, &orig_id) in blocks.iter().enumerate() {
        let orig = &cfg.blocks[orig_id];
        offset_to_block.insert(orig.offset, new_id);
        let term = match orig.term {
            Terminator::Jump(t) => match map_target(t) {
                Some(nt) => Terminator::Jump(nt),
                None => Terminator::End,
            },
            Terminator::Branch {
                cond_op,
                taken,
                not_taken,
            } => {
                match (map_target(taken), map_target(not_taken)) {
                    (Some(t), Some(nt)) => Terminator::Branch {
                        cond_op,
                        taken: t,
                        not_taken: nt,
                    },
                    (None, None) => Terminator::End,
                    (Some(t), None) => Terminator::Branch {
                        cond_op,
                        taken: t,
                        not_taken: usize::MAX, // patched to exit block below
                    },
                    (None, Some(nt)) => Terminator::Branch {
                        cond_op,
                        taken: usize::MAX, // patched to exit block below
                        not_taken: nt,
                    },
                }
            }
            Terminator::End => Terminator::End,
            Terminator::Call { .. } | Terminator::IndirectJump { .. } => Terminator::End,
        };
        sub_blocks.push(BasicBlock {
            id: new_id,
            offset: orig.offset,
            insts: orig.insts.clone(),
            term,
        });
    }

    let needs_exit_blk = sub_blocks.iter().any(|b| {
        matches!(
            b.term,
            Terminator::Branch {
                taken: usize::MAX,
                ..
            } | Terminator::Branch {
                not_taken: usize::MAX,
                ..
            }
        )
    });
    let mut orig_block_ids = blocks.to_vec();
    if needs_exit_blk {
        let exit_id = sub_blocks.len();
        for blk in &mut sub_blocks {
            if let Terminator::Branch {
                taken, not_taken, ..
            } = &mut blk.term
            {
                if *taken == usize::MAX {
                    *taken = exit_id;
                }
                if *not_taken == usize::MAX {
                    *not_taken = exit_id;
                }
            }
        }
        sub_blocks.push(BasicBlock {
            id: exit_id,
            offset: cfg.blocks[merge_block].offset,
            insts: Vec::new(),
            term: Terminator::End,
        });
        orig_block_ids.push(merge_block);
    }

    let sub_cfg = Cfg {
        blocks: sub_blocks,
        offset_to_block,
        modifies_exec: true,
        uses_dynamic_vgprs: cfg.uses_dynamic_vgprs,
        uses_lds: cfg.uses_lds,
        uses_scratch: cfg.uses_scratch,
        max_vgpr: cfg.max_vgpr,
        max_sgpr: cfg.max_sgpr,
        read_sgprs: cfg.read_sgprs,
        read_vgprs: cfg.read_vgprs,
        live_in_sgprs: cfg.live_in_sgprs,
    };
    CallbackSubCfg {
        cfg: sub_cfg,
        orig_block_ids,
    }
}
