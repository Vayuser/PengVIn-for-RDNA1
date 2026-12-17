use std::collections::{HashMap, HashSet};

use super::cfg::{
    Cfg, Region, Terminator, collect_liveness_rw, collect_sgpr_rw, inst_reads_scc, inst_writes_scc,
};
use super::execflow::LaneReg;
use super::lower::LoweringCtx;
use super::ops::*;
use super::target::Wave64;
use super::{ShaderOptions, ShaderStage, SpirvError};

#[doc(hidden)]
#[derive(Debug, Clone, Default)]
pub struct UniformW64Census {
    pub path: &'static str,
    pub refused: &'static str,
    pub refused_cond: &'static str,
    pub refused_arm_yields: Vec<(usize, &'static str)>,
    pub refused_arm_shape: String,
    pub hoisted_ifs: u32,
    pub hoisted_yields: u32,
}

thread_local! {
    pub(crate) static UNIFORM_W64_CENSUS: std::cell::RefCell<Option<UniformW64Census>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn uniform_w64_census(f: impl FnOnce(&mut UniformW64Census)) {
    UNIFORM_W64_CENSUS.with(|c| {
        if let Some(c) = c.borrow_mut().as_mut() {
            f(c);
        }
    });
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Wave64Plan {
    pub active: bool,
    /// True on `Wave64::Paired` `Mesh`/`Amplification` stages with `total_threads > 32` that use
    /// `s_barrier` or Wave64 cross-subgroup ops. Hosts with `maxPreferredMeshWorkGroupInvocations == 32`
    /// execute multi-subgroup Mesh/Task workgroups serially on a single 32-lane subgroup between
    /// workgroup barriers and require every `OpControlBarrier(Workgroup)` to be in strictly
    /// workgroup-uniform control flow.
    pub coop_barrier: bool,
    pub total_threads: u32,
    pub num_warps: u32,
    pub max_waves: u32,
    pub always_has_partner: bool,
    pub needs_ballot: bool,
    pub needs_scalar: bool,
    pub needs_xfer: bool,
    pub needs_lds_sync: bool,
    pub needs_sync: bool,
    pub scalar_stride: u32,
    pub reserved_lds_bytes: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LdsOp {
    None,
    Read,
    Write,
    Atomic,
    Barrier,
}

fn classify_lds_op(inst: &crate::gfx10::Instruction, wave64: bool) -> LdsOp {
    let Some(name) = inst.name() else {
        return LdsOp::None;
    };
    if name == "s_barrier" {
        return LdsOp::Barrier;
    }
    match inst.encoding {
        crate::gfx10::Encoding::Ds => {
            if matches!(
                name,
                "ds_bpermute_b32" | "ds_permute_b32" | "ds_swizzle_b32" | "ds_append" | "ds_consume" | "ds_nop"
            ) {
                LdsOp::None
            } else if name.starts_with("ds_read") {
                LdsOp::Read
            } else if name.starts_with("ds_write") {
                LdsOp::Write
            } else {
                LdsOp::Atomic
            }
        }
        crate::gfx10::Encoding::Mubuf
        | crate::gfx10::Encoding::Mtbuf
        | crate::gfx10::Encoding::Flat
        | crate::gfx10::Encoding::Global
        | crate::gfx10::Encoding::Scratch => match inst.fields(wave64) {
            crate::gfx10::Fields::Buffer { lds: true, .. }
            | crate::gfx10::Fields::Flat { lds: true, .. } => LdsOp::Write,
            _ => LdsOp::None,
        },
        _ => LdsOp::None,
    }
}

pub(crate) fn compute_lds_hazards(cfg: &Cfg, wave64: bool) -> (bool, Vec<(bool, bool)>) {
    let n = cfg.blocks.len();
    if n == 0 {
        return (false, Vec::new());
    }
    let mut in_state = vec![(false, false); n];
    let mut work: Vec<usize> = (0..n).collect();
    let mut in_work = vec![true; n];

    while let Some(b) = work.pop() {
        in_work[b] = false;
        let (mut written, mut read) = in_state[b];
        for inst in &cfg.blocks[b].insts {
            match classify_lds_op(inst, wave64) {
                LdsOp::None => {}
                LdsOp::Barrier => {
                    written = false;
                    read = false;
                }
                LdsOp::Read => {
                    if written {
                        written = false;
                    }
                    read = true;
                }
                LdsOp::Write => {
                    if read {
                        read = false;
                    }
                    written = true;
                }
                LdsOp::Atomic => {
                    written = true;
                    read = true;
                }
            }
        }
        for s in cfg.successors(b) {
            let old = in_state[s];
            let next = (old.0 || written, old.1 || read);
            if next != old {
                in_state[s] = next;
                if !in_work[s] {
                    in_work[s] = true;
                    work.push(s);
                }
            }
        }
    }

    let mut needs_sync = false;
    for (b, blk) in cfg.blocks.iter().enumerate() {
        let (mut written, mut read) = in_state[b];
        for inst in &blk.insts {
            match classify_lds_op(inst, wave64) {
                LdsOp::None => {}
                LdsOp::Barrier => {
                    written = false;
                    read = false;
                }
                LdsOp::Read => {
                    if written {
                        needs_sync = true;
                        written = false;
                    }
                    read = true;
                }
                LdsOp::Write => {
                    if read {
                        needs_sync = true;
                        read = false;
                    }
                    written = true;
                }
                LdsOp::Atomic => {
                    if written || read {
                        needs_sync = true;
                    }
                    written = true;
                    read = true;
                }
            }
        }
    }
    (needs_sync, in_state)
}

fn has_nonuniform_barrier(cfg: &Cfg) -> bool {
    let n = cfg.blocks.len();
    if n <= 1 {
        return false;
    }
    let barrier_blocks: Vec<usize> = cfg
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| b.insts.iter().any(|i| i.name() == Some("s_barrier")))
        .map(|(idx, _)| idx)
        .collect();
    if barrier_blocks.is_empty() {
        return false;
    }

    let can_reach = |from: usize, target: usize| -> bool {
        let mut seen = vec![false; n];
        let mut stack = vec![from];
        seen[from] = true;
        while let Some(u) = stack.pop() {
            if u == target {
                return true;
            }
            for v in cfg.successors(u) {
                if !seen[v] {
                    seen[v] = true;
                    stack.push(v);
                }
            }
        }
        false
    };

    for (i, &b1) in barrier_blocks.iter().enumerate() {
        for &b2 in &barrier_blocks[i + 1..] {
            if !can_reach(b1, b2) && !can_reach(b2, b1) {
                return true;
            }
        }
    }

    let reaches_exit_avoiding = |start: usize, avoid: usize| -> bool {
        let mut seen = vec![false; n];
        let mut stack = vec![start];
        seen[start] = true;
        while let Some(u) = stack.pop() {
            if u == avoid {
                continue;
            }
            if matches!(cfg.blocks[u].term, Terminator::End) {
                return true;
            }
            for v in cfg.successors(u) {
                if !seen[v] {
                    seen[v] = true;
                    stack.push(v);
                }
            }
        }
        false
    };

    for blk in &cfg.blocks {
        if let Terminator::Branch { cond_op, taken, not_taken } = blk.term
            && matches!(
                cond_op,
                "s_cbranch_execz" | "s_cbranch_execnz" | "s_cbranch_vccz" | "s_cbranch_vccnz"
            )
        {
            for &b in &barrier_blocks {
                if (can_reach(taken, b) && reaches_exit_avoiding(not_taken, b))
                    || (can_reach(not_taken, b) && reaches_exit_avoiding(taken, b))
                {
                    return true;
                }
            }
        }
    }
    false
}

pub(crate) fn is_ballot_producer(name: &str) -> bool {
    name.starts_with("v_cmp_")
        || name.starts_with("v_cmpx_")
        || name.contains("_co_")
        || name.starts_with("v_div_scale")
        || name.starts_with("v_mad_u64_u32")
        || name.starts_with("v_mad_i64_i32")
        || name == "s_wqm_b32"
        || name == "s_wqm_b64"
}

fn is_safe_mask_b64_bitwise(name: &str) -> bool {
    matches!(
        name,
        "s_and_b64"
            | "s_or_b64"
            | "s_xor_b64"
            | "s_andn2_b64"
            | "s_orn2_b64"
            | "s_nand_b64"
            | "s_nor_b64"
            | "s_xnor_b64"
            | "s_not_b64"
            | "s_wqm_b64"
    ) || name.ends_with("_saveexec_b64")
        || name.ends_with("_wrexec_b64")
}

pub(crate) fn is_scalar_uniform_vcmp(fields: &crate::gfx10::Fields, name: &str) -> bool {
    if !(name.starts_with("v_cmp_") || name.starts_with("v_cmpx_")) {
        return false;
    }
    if let crate::gfx10::Fields::Valu(v) = fields {
        v.dpp.is_none()
            && v.sdwa.is_none()
            && v.src.iter().all(|o| {
                !matches!(
                    o,
                    crate::gfx10::Operand::Vector { .. } | crate::gfx10::Operand::Attr { .. }
                )
            })
    } else {
        false
    }
}

pub(crate) fn non_exec_ballot_dst(fields: &crate::gfx10::Fields, name: &str) -> Option<u8> {
    use crate::gfx10::{Fields, Operand};
    if name.starts_with("v_cmpx_") {
        return None;
    }
    if name.starts_with("v_cmp_") {
        if let Fields::Valu(v) = fields {
            let code = match v.dst {
                Some(Operand::Scalar { code, .. }) => code,
                _ => 106,
            };
            return (code < 126).then_some(code);
        }
        return None;
    }
    if name.contains("_co_")
        || name.starts_with("v_div_scale")
        || name.starts_with("v_mad_u64_u32")
        || name.starts_with("v_mad_i64_i32")
    {
        if let Fields::Valu(v) = fields {
            let code = match v.carry {
                Some(Operand::Scalar { code, .. }) => code,
                None if name.contains("_co_") => 106,
                _ => return None,
            };
            return (code < 126).then_some(code);
        }
        return None;
    }
    if name == "s_wqm_b64"
        && let Fields::Sop {
            dst: Some(Operand::Scalar { code, .. }),
            ..
        } = fields
    {
        let c = code & 0x7F;
        return (c < 126).then_some(c);
    }
    None
}

pub(crate) fn compute_local_ballots(
    cfg: &Cfg,
    lane_regs: &HashMap<u8, LaneReg>,
) -> HashSet<usize> {
    use crate::gfx10::{Fields, Operand};
    let n = cfg.blocks.len();
    if n == 0 {
        return HashSet::new();
    }
    let mut need_in = vec![[false; 128]; n];
    let mut scc_in = vec![false; n];
    let mut lane_need: HashMap<(u8, u8), u8> = HashMap::new();
    let succs: Vec<Vec<usize>> = (0..n).map(|b| cfg.successors(b)).collect();

    let mark_op = |op: &Operand, need: &mut [bool; 128]| {
        if let Operand::Scalar { code, dwords } = *op {
            for k in 0..dwords.max(1) {
                let c = usize::from(code.saturating_add(k));
                if c < 128 {
                    need[c] = true;
                }
            }
        }
    };
    let mark_const_refs = |ops: &[Operand], need: &mut [bool; 128], scc_need: &mut bool| {
        for o in ops {
            match *o {
                Operand::Const(251) => {
                    need[106] = true;
                    need[107] = true;
                }
                Operand::Const(252) => {
                    need[126] = true;
                    need[127] = true;
                }
                Operand::Const(253) => {
                    *scc_need = true;
                }
                _ => {}
            }
        }
    };

    let step_inst = |inst: &crate::gfx10::Instruction,
                         need: &mut [bool; 128],
                         scc_need: &mut bool,
                         lane_need: &mut HashMap<(u8, u8), u8>,
                         lane_changed: &mut bool,
                         mut record: Option<&mut HashSet<usize>>| {
        let name = inst.name().unwrap_or("");
        let fields = inst.fields(true);

        // Pure SGPR spill/reload (`v_readlane_b32` / `v_writelane_b32`): track word parity
        // (`code & 1`) so cross-word spills (e.g. spilling `vcc_hi` and reloading into an even
        // SGPR) conservatively demand a full 64-bit ballot.
        if name == "v_readlane_b32"
            && let Fields::Valu(v) = &fields
            && let Operand::Vector { reg, .. } = v.src[0]
            && let Some(lane) = super::execflow::const_lane(&v.src[1], true)
            && lane_regs.get(&reg).is_some_and(|lr| lr.pure)
        {
            if let Some(Operand::Scalar { code, .. }) = v.dst {
                let c = usize::from(code);
                if c < 126 {
                    let key = (reg, lane);
                    let parity_bit = 1u8 << (c & 1);
                    let entry = lane_need.entry(key).or_insert(0);
                    let before = *entry;
                    // Bit 2 = full-64 demanded; bits 0..=1 = reloaded into even/odd word.
                    *entry |= parity_bit;
                    if need[c] {
                        *entry |= 4;
                    }
                    if *entry != before {
                        *lane_changed = true;
                    }
                    need[c] = false;
                }
            }
            return;
        }
        if name == "v_writelane_b32"
            && let Fields::Valu(v) = &fields
            && let Some(Operand::Vector { reg, .. }) = v.dst
            && let Some(lane) = super::execflow::const_lane(&v.src[1], true)
            && lane_regs.get(&reg).is_some_and(|lr| lr.pure)
        {
            let flags = lane_need.get(&(reg, lane)).copied().unwrap_or(0);
            let cross_parity = match v.src[0] {
                Operand::Scalar { code, .. } => {
                    let src_bit = 1u8 << (code & 1);
                    (flags & 3) & !src_bit != 0
                }
                _ => false,
            };
            if (flags & 4) != 0 || cross_parity {
                mark_op(&v.src[0], need);
            }
            mark_const_refs(&v.src, need, scc_need);
            return;
        }

        if (matches!(name, "s_mov_b64" | "s_cmov_b64" | "s_cselect_b64")
            || (is_safe_mask_b64_bitwise(name)
                && !name.ends_with("_saveexec_b64")
                && !name.ends_with("_wrexec_b64")))
            && let Fields::Sop { dst, src, .. } = &fields
        {
            let writes_scc = inst_writes_scc(name);
            let dst_c = match *dst {
                Some(Operand::Scalar { code, .. }) => usize::from(code & 0x7F),
                _ => 128,
            };
            let dst_is_exec = dst_c >= 126;
            let dst_demanded = dst_is_exec
                || (dst_c < 126 && need[dst_c])
                || (dst_c + 1 < 126 && need[dst_c + 1]);
            let demand = dst_demanded || (writes_scc && *scc_need);
            if let Some(out) = record.as_deref_mut()
                && name == "s_wqm_b64"
                && !demand
                && dst_c < 126
            {
                out.insert(inst.offset);
            }
            if !dst_is_exec && name != "s_cmov_b64" {
                if dst_c < 126 {
                    need[dst_c] = false;
                }
                if dst_c + 1 < 126 {
                    need[dst_c + 1] = false;
                }
            }
            if writes_scc {
                *scc_need = false;
            }
            if inst_reads_scc(&fields, name) {
                *scc_need = true;
            }
            if demand {
                for s in src {
                    mark_op(s, need);
                }
            }
            mark_const_refs(src, need, scc_need);
            return;
        }

        if name == "s_mov_b32"
            && let Fields::Sop { dst, src, .. } = &fields
        {
            let dst_c = match *dst {
                Some(Operand::Scalar { code, .. }) => usize::from(code & 0x7F),
                _ => 128,
            };
            let cross_parity = match src.first() {
                Some(Operand::Scalar { code, .. }) => (usize::from(code & 0x7F) & 1) != (dst_c & 1),
                _ => false,
            };
            let demand = dst_c >= 126 || cross_parity || (dst_c < 126 && need[dst_c]);
            if dst_c < 126 {
                need[dst_c] = false;
            }
            if demand {
                for s in src {
                    mark_op(s, need);
                }
            }
            mark_const_refs(src, need, scc_need);
            return;
        }

        if let Some(d) = non_exec_ballot_dst(&fields, name) {
            let dc = usize::from(d);
            let demanded = need[dc] || (dc + 1 < 126 && need[dc + 1]);
            if let Some(out) = record.as_deref_mut()
                && !demanded
            {
                out.insert(inst.offset);
            }
            need[dc] = false;
            if dc + 1 < 126 {
                need[dc + 1] = false;
            }
            if let Fields::Valu(v) = &fields {
                let data_n = if super::execflow::lane_mask_bit_src(&fields, name).is_some() {
                    v.src.len().min(2)
                } else {
                    v.src.len()
                };
                for s in &v.src[..data_n] {
                    mark_op(s, need);
                }
                if v.src.iter().any(|o| matches!(o, Operand::Const(253))) {
                    *scc_need = true;
                }
                if v.src.iter().any(|o| matches!(o, Operand::Const(251))) {
                    need[106] = true;
                    need[107] = true;
                }
                if v.src.iter().any(|o| matches!(o, Operand::Const(252))) {
                    need[126] = true;
                    need[127] = true;
                }
            }
            return;
        }

        // Per-lane mask-bit consumers (`v_cndmask_b32`, `v_div_fmas_*`): mask operand does NOT
        // demand a full 64-bit cross-half mask.
        if super::execflow::lane_mask_bit_src(&fields, name).is_some()
            && let Fields::Valu(v) = &fields
        {
            let data_srcs = if name.starts_with("v_div_fmas_") {
                v.src.as_slice()
            } else {
                &v.src[..v.src.len().min(2)]
            };
            for s in data_srcs {
                mark_op(s, need);
            }
            if v.src.iter().any(|o| matches!(o, Operand::Const(253))) {
                *scc_need = true;
            }
            if v.src.iter().any(|o| matches!(o, Operand::Const(251))) {
                need[106] = true;
                need[107] = true;
            }
            if v.src.iter().any(|o| matches!(o, Operand::Const(252))) {
                need[126] = true;
                need[127] = true;
            }
            return;
        }

        let mut r = [false; 128];
        let mut w = [false; 128];
        let (sr, sw) = collect_liveness_rw(inst, &fields, name, true, &mut r, &mut w);
        for c in 0..126 {
            if w[c] {
                need[c] = false;
            }
        }
        if sw {
            *scc_need = false;
        }
        for c in 0..128 {
            if r[c] {
                need[c] = true;
            }
        }
        if sr {
            *scc_need = true;
        }
    };

    let apply_term = |term: &Terminator, need: &mut [bool; 128], scc_need: &mut bool| match term {
        Terminator::Branch { cond_op, .. } => match *cond_op {
            "s_cbranch_scc0" | "s_cbranch_scc1" => *scc_need = true,
            "s_cbranch_vccz" | "s_cbranch_vccnz" => {
                need[106] = true;
                need[107] = true;
            }
            "s_cbranch_execz" | "s_cbranch_execnz" => {
                need[126] = true;
                need[127] = true;
            }
            _ => {}
        },
        Terminator::IndirectJump { src_sgpr } => {
            for k in 0..2u8 {
                let c = usize::from(src_sgpr.saturating_add(k));
                if c < 128 {
                    need[c] = true;
                }
            }
        }
        Terminator::Call { dst_sgpr, .. } => {
            for k in 0..2u8 {
                let c = usize::from(dst_sgpr.saturating_add(k));
                if c < 126 {
                    need[c] = false;
                }
            }
        }
        Terminator::Jump(_) | Terminator::End => {}
    };

    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..n).rev() {
            let mut need = [false; 128];
            let mut scc_need = false;
            for &s in &succs[b] {
                if s < n {
                    for c in 0..128 {
                        need[c] |= need_in[s][c];
                    }
                    scc_need |= scc_in[s];
                }
            }
            apply_term(&cfg.blocks[b].term, &mut need, &mut scc_need);
            for inst in cfg.blocks[b].insts.iter().rev() {
                step_inst(inst, &mut need, &mut scc_need, &mut lane_need, &mut changed, None);
            }
            if need != need_in[b] || scc_need != scc_in[b] {
                need_in[b] = need;
                scc_in[b] = scc_need;
                changed = true;
            }
        }
    }

    let mut local_ballots = HashSet::new();
    let mut dummy_changed = false;
    for b in 0..n {
        let mut need = [false; 128];
        let mut scc_need = false;
        for &s in &succs[b] {
            if s < n {
                for c in 0..128 {
                    need[c] |= need_in[s][c];
                }
                scc_need |= scc_in[s];
            }
        }
        apply_term(&cfg.blocks[b].term, &mut need, &mut scc_need);
        for inst in cfg.blocks[b].insts.iter().rev() {
            step_inst(
                inst,
                &mut need,
                &mut scc_need,
                &mut lane_need,
                &mut dummy_changed,
                Some(&mut local_ballots),
            );
        }
    }
    local_ballots
}

/// Whether `inst` writes memory, judged by its encoding rather than by a name infix: a
/// store or atomic of any memory encoding (a plain `image_store` too), any LDS op other than a
/// read or `ds_nop` (LDS atomics such as `ds_add_u32`, `ds_append`, GWS), and a buffer or flat
/// load that fills LDS.
pub(super) fn writes_any_memory(inst: &crate::gfx10::Instruction, name: &str) -> bool {
    use crate::gfx10::{Encoding as E, Fields};
    match inst.encoding {
        E::Mubuf | E::Mtbuf | E::Mimg | E::Flat | E::Global | E::Scratch | E::Smem => {
            name.contains("store")
                || name.contains("atomic")
                || matches!(inst.fields(true), Fields::Buffer { lds: true, .. } | Fields::Flat { lds: true, .. })
        }
        E::Ds => !(name.starts_with("ds_read") || name == "ds_nop"),
        _ => false,
    }
}

fn is_full32_pure_valu(inst: &crate::gfx10::Instruction, name: &str) -> bool {
    use crate::gfx10::Encoding as E;
    if !matches!(inst.encoding, E::Vop1 | E::Vop2 | E::Vop3 | E::Vop3p) {
        return false;
    }
    if name.starts_with("v_cmp_")
        || name.starts_with("v_cmpx_")
        || name.starts_with("v_mbcnt_")
        || name.starts_with("v_permlane")
        || name.starts_with("v_movrel")
        || name.starts_with("v_swaprel")
        || name.starts_with("v_div_fmas_")
        || name.contains("_co_ci_")
        || name.contains("_fmac_")
        || name.contains("_mac_")
        || name.contains("dot2c")
        || name.contains("dot4c")
        || name.contains("dot8c")
        || matches!(
            name,
            "v_readlane_b32"
                | "v_readfirstlane_b32"
                | "v_writelane_b32"
                | "v_swap_b32"
                | "v_nop"
                | "v_cndmask_b32"
                | "v_fma_mixlo_f16"
                | "v_fma_mixhi_f16"
        )
    {
        return false;
    }
    // Partial 16-bit VALU writes preserve the unmodified 16-bit half of `v.dst`, so a
    // scalar-input 16-bit write onto a per-lane VGPR does NOT make `v.dst` wave-uniform.
    let is_full32_with_16_suffix = name.starts_with("v_pk_")
        || name.starts_with("v_cvt_pk")
        || name.starts_with("v_dot")
        || matches!(
            name,
            "v_pack_b32_f16"
                | "v_cvt_f32_f16"
                | "v_mad_u32_u16"
                | "v_mad_i32_i16"
                | "v_sad_u16"
        );
    is_full32_with_16_suffix
        || !(name.ends_with("_f16")
            || name.ends_with("_i16")
            || name.ends_with("_u16")
            || name.ends_with("_b16")
            || name.starts_with("v_cvt_f16_")
            || name.starts_with("v_cvt_i16_")
            || name.starts_with("v_cvt_u16_")
            || name.starts_with("v_cvt_norm_i16_")
            || name.starts_with("v_cvt_norm_u16_"))
}

fn is_uniform_valu_write(
    inst: &crate::gfx10::Instruction,
    name: &str,
    uniform_v: &[bool; 256],
) -> Option<u8> {
    use crate::gfx10::{Fields, Operand};
    if !is_full32_pure_valu(inst, name) {
        return None;
    }
    let Fields::Valu(v) = inst.fields(true) else {
        return None;
    };
    if v.dpp.is_some() || v.sdwa.is_some() {
        return None;
    }
    let Some(Operand::Vector { reg, dwords }) = v.dst else {
        return None;
    };
    if dwords > 1 {
        return None;
    }
    let all_uniform = v.src.iter().all(|o| match *o {
        Operand::Attr { .. } | Operand::Const(252) => false,
        Operand::Vector { reg: vr, dwords: dw } => (0..dw.max(1)).all(|k| {
            let idx = usize::from(vr) + usize::from(k);
            idx < 256 && uniform_v[idx]
        }),
        _ => true,
    });
    all_uniform.then_some(reg)
}

fn is_uniform_buffer_load_write(
    inst: &crate::gfx10::Instruction,
    name: &str,
    fields: &crate::gfx10::Fields,
    uniform_v: &[bool; 256],
) -> Option<(u8, u8)> {
    use crate::gfx10::{Encoding, Fields, Operand};
    if !matches!(inst.encoding, Encoding::Mubuf | Encoding::Mtbuf) {
        return None;
    }
    if !name.contains("_load_") || name.contains("_atomic_") {
        return None;
    }
    let Fields::Buffer {
        data: Some(Operand::Vector { reg, dwords }),
        addr,
        rsrc,
        soffset,
        offen,
        idxen,
        lds,
        tfe,
        cache,
        ..
    } = *fields
    else {
        return None;
    };
    if lds || tfe || cache.glc || cache.slc {
        return None;
    }
    if !matches!(rsrc, Operand::Scalar { .. }) {
        return None;
    }
    if matches!(soffset, Operand::Vector { .. } | Operand::Attr { .. } | Operand::Const(252)) {
        return None;
    }
    if offen || idxen {
        let Operand::Vector { reg: ar, dwords: adw } = addr else {
            return None;
        };
        if !(0..adw.max(1)).all(|k| {
            let idx = usize::from(ar) + usize::from(k);
            idx < 256 && uniform_v[idx]
        }) {
            return None;
        }
    }
    Some((reg, dwords.max(1)))
}

pub(crate) fn compute_uniform_readfirstlanes(
    cfg: &Cfg,
    opts: &ShaderOptions,
    rq: &super::rayquery::Plan,
) -> HashSet<usize> {
    use crate::gfx10::{Fields, Operand};
    let mut out = HashSet::new();
    let exec_in = super::execflow::analyze(
        cfg,
        true,
        opts.stage == ShaderStage::Pixel,
        opts.dispatch_threads && opts.stage == ShaderStage::Compute,
        rq,
    );
    let pixel = opts.stage == ShaderStage::Pixel;
    for (b, blk) in cfg.blocks.iter().enumerate() {
        let mut st = exec_in.get(b).cloned();
        let mut uniform_v = [false; 256];
        for inst in &blk.insts {
            let name = inst.name().unwrap_or("");
            let fields = inst.fields(true);
            let is_all = st
                .as_ref()
                .is_some_and(|s| s.exec == super::execflow::ALL);
            if name == "v_readfirstlane_b32"
                && let Fields::Valu(v) = &fields
                && let Some(&Operand::Vector { reg, .. }) = v.src.first()
                && uniform_v[usize::from(reg)]
            {
                out.insert(inst.offset);
            }
            if let Some(reg) = is_uniform_valu_write(inst, name, &uniform_v) {
                uniform_v[usize::from(reg)] = is_all;
            } else if let Some((reg, dwords)) =
                is_uniform_buffer_load_write(inst, name, &fields, &uniform_v)
            {
                for k in 0..dwords {
                    let r = usize::from(reg) + usize::from(k);
                    if r < 256 {
                        uniform_v[r] = is_all;
                    }
                }
            } else {
                if name.starts_with("v_movrel") || name.starts_with("v_swaprel") {
                    uniform_v.fill(false);
                }
                let mut clear_op = |op: &Operand| {
                    if let Operand::Vector { reg, dwords } = *op {
                        for k in 0..dwords.max(1) {
                            let r = usize::from(reg) + usize::from(k);
                            if r < 256 {
                                uniform_v[r] = false;
                            }
                        }
                    }
                };
                match &fields {
                    Fields::Valu(v) => {
                        if let Some(d) = &v.dst {
                            clear_op(d);
                        }
                        if name == "v_swap_b32" {
                            for s in &v.src {
                                clear_op(s);
                            }
                        }
                    }
                    Fields::Vintrp { dst, .. } => clear_op(dst),
                    Fields::Ds { dst, .. } | Fields::Flat { dst, .. } => {
                        if let Some(d) = dst {
                            clear_op(d);
                        }
                    }
                    Fields::Buffer { data, .. } => {
                        if let Some(d) = data {
                            clear_op(d);
                        }
                    }
                    Fields::Image { data, .. } => clear_op(data),
                    Fields::Sop { .. }
                    | Fields::Sopp { .. }
                    | Fields::Smem { .. }
                    | Fields::Exp { .. } => {}
                }
            }
            if let Some(s) = st.as_mut() {
                s.step(inst, true, pixel);
            }
        }
    }
    out
}

pub(crate) fn w64_inst_allows_pending_rfl(name: &str) -> bool {
    name == "v_readfirstlane_b32"
        || name == "s_nop"
        || name == "v_nop"
        || name.starts_with("s_waitcnt")
        || name == "s_clause"
}

fn compute_max_rfl_batch(cfg: &Cfg, uniform_rfl: &HashSet<usize>) -> u32 {
    use crate::gfx10::{Fields, NULL, Operand};
    let mut best = 1u32;
    for blk in &cfg.blocks {
        let mut pending = [false; 128];
        let mut count = 0u32;
        for inst in &blk.insts {
            let name = inst.name().unwrap_or("");
            if !w64_inst_allows_pending_rfl(name) {
                pending = [false; 128];
                count = 0;
                continue;
            }
            let fields = inst.fields(true);
            let mut sr = [false; 128];
            let mut sw = [false; 128];
            super::cfg::collect_sgpr_rw(&fields, name, &mut sr, &mut sw);
            if (0..126).any(|c| sr[c] && pending[c]) || sw[126] || sw[127] {
                pending = [false; 128];
                count = 0;
            }
            if name == "v_readfirstlane_b32" && !uniform_rfl.contains(&inst.offset) {
                if let Fields::Valu(v) = &fields
                    && let Some(Operand::Scalar { code, .. }) = v.dst
                    && code != NULL
                    && code < 126
                {
                    let idx = usize::from(code & 0x7F);
                    if !pending[idx] {
                        pending[idx] = true;
                        count += 1;
                        if count > best {
                            best = count;
                        }
                    }
                } else {
                    pending = [false; 128];
                    count = 0;
                }
            } else {
                for c in 0..126 {
                    if sw[c] && pending[c] {
                        pending[c] = false;
                        count = count.saturating_sub(1);
                    }
                }
            }
        }
    }
    best.min(8)
}

pub(crate) fn inst_yield_reason(
    inst: &crate::gfx10::Instruction,
    plan: &Wave64Plan,
    lane_regs: &HashMap<u8, LaneReg>,
    uniform_rfl: &HashSet<usize>,
    local_ballots: &HashSet<usize>,
    barriers_left_out: &HashSet<usize>,
) -> Option<&'static str> {
    let name = inst.name()?;
    if name == "s_barrier" {
        return (!barriers_left_out.contains(&inst.offset)).then_some(name);
    }
    if !plan.active {
        return None;
    }
    if plan.needs_lds_sync && classify_lds_op(inst, true) != LdsOp::None {
        return Some("lds");
    }
    if is_ballot_producer(name) {
        let fields = inst.fields(true);
        if !local_ballots.contains(&inst.offset) && !is_scalar_uniform_vcmp(&fields, name) {
            return Some(name);
        }
    }
    if (name == "v_readfirstlane_b32" && !uniform_rfl.contains(&inst.offset))
        || matches!(name, "ds_append" | "ds_consume")
    {
        return Some(name);
    }
    if name == "v_readlane_b32" {
        let is_pure = if let crate::gfx10::Fields::Valu(v) = inst.fields(true)
            && let crate::gfx10::Operand::Vector { reg, .. } = v.src[0]
            && super::execflow::const_lane(&v.src[1], true).is_some()
        {
            lane_regs.get(&reg).is_some_and(|lr| lr.pure)
        } else {
            false
        };
        if !is_pure {
            return Some(name);
        }
    }
    None
}

fn compute_block_yields(
    cfg: &Cfg,
    plan: &Wave64Plan,
    lane_regs: &HashMap<u8, LaneReg>,
    uniform_rfl: &HashSet<usize>,
    local_ballots: &HashSet<usize>,
    barriers_left_out: &HashSet<usize>,
) -> Vec<bool> {
    cfg.blocks
        .iter()
        .map(|blk| {
            blk.insts.iter().any(|inst| {
                inst_yield_reason(inst, plan, lane_regs, uniform_rfl, local_ballots, barriers_left_out)
                    .is_some()
            })
        })
        .collect()
}

fn region_is_coop_inlineable(region: &Region, block_yields: &[bool], loop_depth: usize) -> bool {
    match region {
        Region::Block(b) => !block_yields[*b],
        Region::End(_) | Region::Return => false,
        Region::Break | Region::Continue | Region::Exit(_) => loop_depth > 0,
        Region::Seq(items) | Region::Dispatch(items) => items
            .iter()
            .all(|item| region_is_coop_inlineable(item, block_yields, loop_depth)),
        Region::If {
            header,
            then_body,
            else_body,
            ..
        } => {
            !block_yields[*header]
                && region_is_coop_inlineable(then_body, block_yields, loop_depth)
                && else_body
                    .as_ref()
                    .is_none_or(|e| region_is_coop_inlineable(e, block_yields, loop_depth))
        }
        Region::Loop(body) => region_is_coop_inlineable(body, block_yields, loop_depth + 1),
    }
}

fn region_has_yield(region: &Region, block_yields: &[bool]) -> bool {
    match region {
        Region::Block(b) | Region::End(b) => block_yields[*b],
        Region::Return | Region::Break | Region::Continue | Region::Exit(_) => false,
        Region::Seq(items) | Region::Dispatch(items) => {
            items.iter().any(|item| region_has_yield(item, block_yields))
        }
        Region::If {
            header,
            then_body,
            else_body,
            ..
        } => {
            block_yields[*header]
                || region_has_yield(then_body, block_yields)
                || else_body
                    .as_ref()
                    .is_some_and(|e| region_has_yield(e, block_yields))
        }
        Region::Loop(body) => region_has_yield(body, block_yields),
    }
}

fn region_entry_block(region: &Region) -> Option<usize> {
    match region {
        Region::Block(b) | Region::End(b) => Some(*b),
        Region::If { header, .. } => Some(*header),
        Region::Seq(items) => items.iter().find_map(region_entry_block),
        Region::Loop(body) => region_entry_block(body),
        Region::Return
        | Region::Break
        | Region::Continue
        | Region::Exit(_)
        | Region::Dispatch(_) => None,
    }
}

fn region_has_no_exits(region: &Region, loop_depth: usize) -> bool {
    match region {
        Region::Block(_) => true,
        Region::End(_) | Region::Return => false,
        Region::Break | Region::Continue | Region::Exit(_) => loop_depth > 0,
        Region::Seq(items) | Region::Dispatch(items) => items
            .iter()
            .all(|item| region_has_no_exits(item, loop_depth)),
        Region::If {
            then_body,
            else_body,
            ..
        } => {
            region_has_no_exits(then_body, loop_depth)
                && else_body
                    .as_ref()
                    .is_none_or(|e| region_has_no_exits(e, loop_depth))
        }
        Region::Loop(body) => region_has_no_exits(body, loop_depth + 1),
    }
}

fn region_visit_blocks(r: &Region, f: &mut impl FnMut(usize)) {
    match r {
        Region::Block(b) | Region::End(b) => f(*b),
        Region::Return | Region::Break | Region::Continue | Region::Exit(_) => {}
        Region::Seq(v) | Region::Dispatch(v) => v.iter().for_each(|x| region_visit_blocks(x, f)),
        Region::If {
            header,
            then_body,
            else_body,
            ..
        } => {
            f(*header);
            region_visit_blocks(then_body, f);
            if let Some(e) = else_body.as_deref() {
                region_visit_blocks(e, f);
            }
        }
        Region::Loop(body) => region_visit_blocks(body, f),
    }
}

fn region_is_empty(region: &Region) -> bool {
    match region {
        Region::Seq(items) => items.iter().all(region_is_empty),
        _ => false,
    }
}

pub(crate) fn extract_single_block_loop(body: &Region) -> Option<(usize, &'static str, bool)> {
    match body {
        Region::If {
            header,
            cond_op,
            then_body,
            else_body,
        } => match (then_body.as_ref(), else_body.as_deref()) {
            (Region::Continue, Some(Region::Break)) => Some((*header, cond_op, true)),
            (Region::Break, Some(Region::Continue)) => Some((*header, cond_op, false)),
            _ => None,
        },
        Region::Seq(items) if items.len() == 2 => {
            if let Region::If {
                header,
                cond_op,
                then_body,
                else_body: None,
            } = &items[0]
            {
                match (then_body.as_ref(), &items[1]) {
                    (Region::Continue, Region::Break) => Some((*header, cond_op, true)),
                    (Region::Break, Region::Continue) => Some((*header, cond_op, false)),
                    _ => None,
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HalfTaint {
    /// Identical value on both 32-lane half-warps (exact Wave64 value).
    Uniform,
    /// Per-half-warp 64-bit lane mask (`lo` exact on lanes 0..31, `hi` exact on lanes 32..63).
    Mask,
    /// Per-half-warp lane mask produced by a wave-uniform predicate (`pred ? EXEC_eid : 0`)
    /// under `exec_mask_id == eid`; all active lanes under any subset of `eid` share the same
    /// boolean outcome.
    UniformPredMask(u32),
    /// Per-half-warp 32-bit 0/1 boolean saved from `SCC` produced by a wave-uniform predicate
    /// masked with `EXEC` (`exec_mask_id == eid`): `0` whenever `my_word(EXEC_eid) == 0`,
    /// otherwise identical across both half-warps.
    UniformPredBool(u32),
    /// Lane mask written only on the `my_exec != 0` arm of an `EXEC`-zero `If` (or masked via
    /// `s_andn2_b64 dst, _, exec`) while `exec_mask_id` was `eid`; exact on every 1-bit of `eid`
    /// (and any subset of `eid`) and promoted to `Mask` when masked against a subset `EXEC`.
    MaskIfExec(u32),
    /// Lane-exact scalar inside an active equality-partitioned waterfall loop iteration.
    Waterfall,
    /// Divergent scalar across half-warps; must not be read and must be dead on region exit.
    Divergent,
}

impl HalfTaint {
    fn is_exact_mask(self) -> bool {
        matches!(self, Self::Uniform | Self::Mask | Self::UniformPredMask(_))
    }

    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Uniform, Self::Uniform) => Self::Uniform,
            (Self::UniformPredMask(a), Self::UniformPredMask(b)) if a != 0 && a == b => {
                Self::UniformPredMask(a)
            }
            (Self::UniformPredBool(a), Self::UniformPredBool(b)) if a != 0 && a == b => {
                Self::UniformPredBool(a)
            }
            (
                Self::Uniform | Self::Mask | Self::UniformPredMask(_),
                Self::Uniform | Self::Mask | Self::UniformPredMask(_),
            ) => Self::Mask,
            (Self::MaskIfExec(a), Self::MaskIfExec(b)) if a == b => Self::MaskIfExec(a),
            (Self::MaskIfExec(g), x) | (x, Self::MaskIfExec(g)) if x.is_exact_mask() => {
                Self::MaskIfExec(g)
            }
            (Self::Waterfall, Self::Waterfall) => Self::Waterfall,
            _ => Self::Divergent,
        }
    }

    fn combine_mask(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Uniform, Self::Uniform) => Some(Self::Uniform),
            (
                Self::Uniform | Self::Mask | Self::UniformPredMask(_),
                Self::Uniform | Self::Mask | Self::UniformPredMask(_),
            ) => Some(Self::Mask),
            (Self::MaskIfExec(a), Self::MaskIfExec(b)) if a == b => Some(Self::MaskIfExec(a)),
            (Self::MaskIfExec(g), x) | (x, Self::MaskIfExec(g)) if x.is_exact_mask() => {
                Some(Self::MaskIfExec(g))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SccTaint {
    Uniform,
    /// `SCC == (my_word(EXEC) != 0)` from a recorded `local_scc64` `EXEC`-writing op.
    MaskExecNz,
    /// `SCC == (B && my_word(EXEC_eid) != 0)` where `B` is wave-uniform.
    UniformPredNz(u32),
    /// `SCC == (my_word(s[reg:reg+1]) != 0)` from a 64-bit mask op at `inst_off` (not yet
    /// recorded in `local_scc64` until a loop branch consumes it).
    MaskPairNz { reg: u8, inst_off: usize },
    /// Pure function of the current equality-partitioned waterfall key (valid only inside
    /// a waterfall loop iteration; never allowed to drive a branch).
    Waterfall,
    Divergent,
}

impl SccTaint {
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Uniform, Self::Uniform) => Self::Uniform,
            (Self::MaskExecNz, Self::MaskExecNz) => Self::MaskExecNz,
            (Self::UniformPredNz(a), Self::UniformPredNz(b)) if a != 0 && a == b => {
                Self::UniformPredNz(a)
            }
            (
                Self::MaskPairNz { reg: r1, inst_off: o1 },
                Self::MaskPairNz { reg: r2, inst_off: o2 },
            ) if r1 == r2 && o1 == o2 => Self::MaskPairNz { reg: r1, inst_off: o1 },
            (Self::Waterfall, Self::Waterfall) => Self::Waterfall,
            _ => Self::Divergent,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct HalfStateData {
    sgpr: [HalfTaint; 128],
    /// Source word parity (`0` = low 32-bit word, `1` = high 32-bit word) for per-half-warp
    /// mask words temporarily moved/swapped through opposite-parity SGPRs.
    parity: [u8; 128],
    z_depth: [u32; 128],
    /// Copy-equivalence value ID (`0` = unknown/distinct, `> 0` = shared SSA identity copied
    /// through `s_mov_b64`/`s_mov_b32`/pure `v_writelane_b32`/`v_readlane_b32`).
    val_id: [u32; 128],
    /// True when 64-bit SGPR pair starting at `c` holds a wave-uniform all-0 or all-1 mask
    /// (`0x0` or `0xFFFF_FFFF_FFFF_FFFF`, e.g. from `s_cselect_b64 dst, -1, 0`).
    uniform_bool_mask: [bool; 128],
    /// True when 64-bit SGPR pair starting at `c` is provably non-zero in this half-warp's word.
    known_nz: [bool; 128],
    /// Known compile-time 32-bit literal value in SGPR `c` (survives diverged loops/branches
    /// when every exit/arm unconditionally assigns the exact same literal constant).
    const_val: [Option<u32>; 128],
    /// True when SGPR `c` is provably a uniform `0` or `1` boolean (e.g. from `s_mov_b32 dst, src_scc`),
    /// so `s_cmp_lg_i32/u32 c, 0` followed by `s_mov_b32 dst, src_scc` is an exact identity on `val_id[c]`.
    bool01: [bool; 128],
    /// `(mask_vid, old_vid)` recording that whenever the 64-bit mask identified by `mask_vid`
    /// is `0`, SGPR `c` equals `old_vid` (e.g., `s_andn2_b64 dst, src, exec` followed by
    /// `s_or_b64 dst, dst, v_cmp_res`), so skipping it when `mask == 0` preserves exact `Mask`.
    eq_when_zero: [(u32, u32); 128],
    /// `mask_vid` (`> 0`) recording that whenever the 64-bit mask identified by `mask_vid` is
    /// `0`, SGPR `c` is provably `0` (e.g., `v_cmp_*` under `EXEC == mask_vid`).
    zero_when_zero: [u32; 128],
    scc: SccTaint,
    /// When `scc == SccTaint::Uniform` was produced by `s_cmp_lg_i32/u32 s, 0` on a `bool01`
    /// SGPR `s`, records `val_id[s]` so `s_mov_b32 dst, src_scc` preserves `val_id[s]`.
    scc_bool_vid: u32,
    /// `(taint, source_word_parity, z_depth, val_id)` for pure `lane_regs` scalar spill slots.
    lanes: HashMap<(u8, u8), (HalfTaint, u8, u32, u32)>,
    /// Generation counter incremented on every `EXEC` write; tags `MaskIfExec(gen)`.
    exec_gen: u32,
    /// `val_id` representing the current `EXEC` mask (for VGPR uniformity subset tracking).
    exec_mask_id: u32,
    /// For each VGPR `r`, `0` if not wave-uniform, else the `exec_mask_id` under which `v[r]`
    /// was written with an identical value across all active lanes.
    vgpr_u_exec: [u32; 256],
    exec_known_nz: bool,
    /// Per-exit states saved by an immediately preceding `Region::Loop` that used `Region::Exit(k)`:
    /// `(d_loop, diverged, exit_idx -> joined_state)` consumed by the following `Region::Dispatch`.
    pending_dispatch: Option<(u32, bool, HashMap<u32, HalfState>)>,
    /// Minimum `z_depth` required on `EXEC` (`s[126:127]`) after a half-warp early-exited via
    /// `s_cbranch_execz -> Return/End` in a barrier-free `LocalHalf` suffix. Any subsequent
    /// instruction that depends on `EXEC` must keep `z_depth[126..=127] >= exit_exec_depth` so
    /// the exited half-warp would provably have stayed `EXEC == 0` for the entire rest of the shader.
    exit_exec_depth: u32,
}

/// Heap-boxed so recursive `step_region` frames stay tiny even on deeply nested shaders.
#[derive(Clone, PartialEq, Eq)]
struct HalfState(Box<HalfStateData>);

impl std::ops::Deref for HalfState {
    type Target = HalfStateData;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for HalfState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl HalfState {
    fn entry(exec_known_nz: bool) -> Self {
        let mut st = Box::new(HalfStateData {
            sgpr: [HalfTaint::Uniform; 128],
            parity: std::array::from_fn(|c| (c & 1) as u8),
            z_depth: [0; 128],
            val_id: [0; 128],
            uniform_bool_mask: [false; 128],
            known_nz: [false; 128],
            const_val: [None; 128],
            bool01: [false; 128],
            eq_when_zero: [(0, 0); 128],
            zero_when_zero: [0; 128],
            scc: SccTaint::Uniform,
            scc_bool_vid: 0,
            lanes: HashMap::new(),
            exec_gen: 1,
            exec_mask_id: 127, // matches initial `val_id[126]`
            vgpr_u_exec: [0; 256],
            exec_known_nz,
            pending_dispatch: None,
            exit_exec_depth: 0,
        });
        for (i, v) in st.val_id.iter_mut().enumerate() {
            *v = (i as u32) + 1;
        }
        if exec_known_nz {
            st.known_nz[126] = true;
            st.known_nz[127] = true;
        }
        Self(st)
    }

    fn ensure_val_ids(&mut self, tracker: &mut HalfTracker) {
        for c in 0..128 {
            if self.val_id[c] == 0
                && (self.sgpr[c].is_exact_mask()
                    || matches!(self.sgpr[c], HalfTaint::MaskIfExec(_)))
            {
                self.val_id[c] = tracker.fresh();
            }
        }
        for (t, _, _, v) in self.lanes.values_mut() {
            if *v == 0 && (t.is_exact_mask() || matches!(t, HalfTaint::MaskIfExec(_))) {
                *v = tracker.fresh();
            }
        }
    }

    fn join(&self, other: &Self, fallback_eid: u32) -> Self {
        let mut out = self.0.clone();
        out.pending_dispatch = None;
        out.exit_exec_depth = self.exit_exec_depth.max(other.exit_exec_depth);
        for c in 0..128 {
            let mut t = self.sgpr[c].join(other.sgpr[c]);
            let p = if matches!(
                t,
                HalfTaint::Mask | HalfTaint::UniformPredMask(_) | HalfTaint::MaskIfExec(_)
            ) {
                if self.sgpr[c] == HalfTaint::Uniform {
                    other.parity[c]
                } else if other.sgpr[c] == HalfTaint::Uniform || self.parity[c] == other.parity[c] {
                    self.parity[c]
                } else {
                    t = HalfTaint::Divergent;
                    (c & 1) as u8
                }
            } else {
                (c & 1) as u8
            };
            out.sgpr[c] = t;
            out.parity[c] = p;
            out.z_depth[c] = if t == HalfTaint::Divergent {
                0
            } else {
                self.z_depth[c].min(other.z_depth[c])
            };
            out.val_id[c] = if t != HalfTaint::Divergent
                && self.val_id[c] != 0
                && self.val_id[c] == other.val_id[c]
            {
                self.val_id[c]
            } else {
                0
            };
            out.uniform_bool_mask[c] = self.uniform_bool_mask[c] && other.uniform_bool_mask[c];
            out.known_nz[c] = self.known_nz[c] && other.known_nz[c];
            out.const_val[c] = if self.const_val[c] == other.const_val[c] {
                self.const_val[c]
            } else {
                None
            };
            out.bool01[c] = self.bool01[c] && other.bool01[c];
            out.eq_when_zero[c] = if self.eq_when_zero[c] == other.eq_when_zero[c] {
                self.eq_when_zero[c]
            } else {
                (0, 0)
            };
            out.zero_when_zero[c] = if self.zero_when_zero[c] == other.zero_when_zero[c] {
                self.zero_when_zero[c]
            } else {
                0
            };
        }
        out.lanes.clear();
        for (&k, &(t1, p1, z1, v1)) in &self.lanes {
            if let Some(&(t2, p2, z2, v2)) = other.lanes.get(&k) {
                let mut t = t1.join(t2);
                if t == HalfTaint::Mask && p1 != p2 {
                    t = HalfTaint::Divergent;
                }
                let vid = if v1 != 0 && v1 == v2 { v1 } else { 0 };
                out.lanes.insert(k, (t, p1, z1.min(z2), vid));
            } else {
                let t = t1.join(HalfTaint::Uniform);
                out.lanes.insert(k, (t, p1, 0, 0));
            }
        }
        for (&k, &(t2, p2, _, _)) in &other.lanes {
            if !self.lanes.contains_key(&k) {
                let t = HalfTaint::Uniform.join(t2);
                out.lanes.insert(k, (t, p2, 0, 0));
            }
        }
        for r in 0..256 {
            if self.vgpr_u_exec[r] == 0 || self.vgpr_u_exec[r] != other.vgpr_u_exec[r] {
                out.vgpr_u_exec[r] = 0;
            }
        }
        out.exec_gen = if self.exec_gen != 0 && self.exec_gen == other.exec_gen {
            self.exec_gen
        } else {
            0
        };
        out.exec_mask_id = if self.exec_mask_id != 0 && self.exec_mask_id == other.exec_mask_id {
            self.exec_mask_id
        } else {
            fallback_eid
        };
        out.scc = self.scc.join(other.scc);
        out.scc_bool_vid = if self.scc_bool_vid != 0 && self.scc_bool_vid == other.scc_bool_vid {
            self.scc_bool_vid
        } else {
            0
        };
        out.exec_known_nz = self.exec_known_nz && other.exec_known_nz;
        Self(out)
    }

    fn op64_is_uniform_bool_mask(&self, op: &crate::gfx10::Operand) -> bool {
        match *op {
            crate::gfx10::Operand::Const(128 | 193) => true, // 0 or -1
            crate::gfx10::Operand::Scalar { code, dwords } => {
                let c = usize::from(code & 0x7F);
                c < 127
                    && self.sgpr[c] == HalfTaint::Uniform
                    && self.uniform_bool_mask[c]
                    && (dwords < 2
                        || (self.sgpr[c + 1] == HalfTaint::Uniform
                            && self.uniform_bool_mask[c + 1]))
            }
            _ => false,
        }
    }

    fn op64_known_nz(&self, op: &crate::gfx10::Operand) -> bool {
        match *op {
            crate::gfx10::Operand::Const(193) => true, // -1 (all 64 bits set)
            crate::gfx10::Operand::Scalar { code, .. } => {
                let c = usize::from(code & 0x7F);
                if c == 126 {
                    self.exec_known_nz
                } else {
                    c < 126 && self.known_nz[c] && self.known_nz[c + 1]
                }
            }
            _ => false,
        }
    }

    fn clamp_z_depth(&mut self, max_d: u32) {
        for z in &mut self.z_depth {
            if *z > max_d && *z != u32::MAX {
                *z = max_d;
            }
        }
        for (_, _, z, _) in self.lanes.values_mut() {
            if *z > max_d && *z != u32::MAX {
                *z = max_d;
            }
        }
    }

    /// Collapses `z_depth` after a diverged one-arm-exits branch or loop break/continue at
    /// `branch_d` back to `target_d`: registers provably zero for this branch (`>= branch_d`)
    /// clamp to `target_d`, while registers NOT provably zero for this branch (`< branch_d`)
    /// drop to `0` so they cannot falsely satisfy `>= target_d` in the fallthrough or backedge.
    fn collapse_diverged_depth(&mut self, branch_d: u32, target_d: u32) {
        for z in &mut self.z_depth {
            if *z != u32::MAX {
                *z = if *z >= branch_d { target_d } else { 0 };
            }
        }
        for (_, _, z, _) in self.lanes.values_mut() {
            if *z != u32::MAX {
                *z = if *z >= branch_d { target_d } else { 0 };
            }
        }
    }

    fn op64_taint(&self, op: &crate::gfx10::Operand) -> HalfTaint {
        match *op {
            crate::gfx10::Operand::Scalar { code, dwords } => {
                let c = usize::from(code & 0x7F);
                let word_t = |idx: usize| -> HalfTaint {
                    if idx >= 128 {
                        return HalfTaint::Uniform;
                    }
                    let t = self.sgpr[idx];
                    if matches!(
                        t,
                        HalfTaint::Mask | HalfTaint::UniformPredMask(_) | HalfTaint::MaskIfExec(_)
                    ) && self.parity[idx] != (idx & 1) as u8
                    {
                        HalfTaint::Divergent
                    } else {
                        t
                    }
                };
                let lo = word_t(c);
                if dwords >= 2 && c + 1 < 128 {
                    lo.join(word_t(c + 1))
                } else {
                    lo
                }
            }
            crate::gfx10::Operand::Const(251) => {
                if self.sgpr[106] == HalfTaint::Uniform && self.sgpr[107] == HalfTaint::Uniform {
                    HalfTaint::Uniform
                } else {
                    HalfTaint::Divergent
                }
            }
            crate::gfx10::Operand::Const(252) => {
                if self.sgpr[126] == HalfTaint::Uniform && self.sgpr[127] == HalfTaint::Uniform {
                    HalfTaint::Uniform
                } else {
                    HalfTaint::Divergent
                }
            }
            crate::gfx10::Operand::Const(253) => {
                if self.scc == SccTaint::Uniform {
                    HalfTaint::Uniform
                } else {
                    HalfTaint::Divergent
                }
            }
            _ => HalfTaint::Uniform,
        }
    }

    fn op64_zdepth(&self, op: &crate::gfx10::Operand) -> u32 {
        match *op {
            crate::gfx10::Operand::Scalar { code, dwords } => {
                let c = usize::from(code & 0x7F);
                let lo = if c < 128 { self.z_depth[c] } else { 0 };
                if dwords >= 2 && c + 1 < 128 {
                    lo.min(self.z_depth[c + 1])
                } else {
                    lo
                }
            }
            crate::gfx10::Operand::Const(128) | crate::gfx10::Operand::Literal(0) => u32::MAX,
            _ => 0,
        }
    }

    fn op64_val_ids(&self, op: &crate::gfx10::Operand) -> (u32, u32) {
        match *op {
            crate::gfx10::Operand::Scalar { code, dwords } => {
                let c = usize::from(code & 0x7F);
                let lo = if c < 128 { self.val_id[c] } else { 0 };
                let hi = if dwords >= 2 && c + 1 < 128 {
                    self.val_id[c + 1]
                } else {
                    0
                };
                (lo, hi)
            }
            _ => (0, 0),
        }
    }
}

struct HalfTracker {
    next_id: u32,
    exec_parent: HashMap<u32, u32>,
}

impl HalfTracker {
    fn new() -> Self {
        Self {
            next_id: 256,
            exec_parent: HashMap::new(),
        }
    }

    fn fresh(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(256);
        id
    }

    fn narrow_exec(&mut self, state: &mut HalfState) {
        let prev = state.exec_mask_id;
        let id = self.fresh();
        if prev != 0 {
            self.exec_parent.insert(id, prev);
        }
        state.exec_gen = state.exec_gen.wrapping_add(1);
        state.exec_mask_id = id;
        state.val_id[126] = id;
        state.val_id[127] = self.fresh();
    }

    fn set_exec_mask_id(&mut self, state: &mut HalfState, new_lo_id: u32, new_hi_id: u32) {
        state.exec_gen = state.exec_gen.wrapping_add(1);
        let id = if new_lo_id != 0 { new_lo_id } else { self.fresh() };
        state.exec_mask_id = id;
        state.val_id[126] = id;
        state.val_id[127] = if new_hi_id != 0 { new_hi_id } else { self.fresh() };
    }

    fn exec_is_subset_of(&self, mut cur: u32, superset: u32) -> bool {
        if superset == 0 || cur == 0 {
            return false;
        }
        for _ in 0..32 {
            if cur == superset {
                return true;
            }
            let Some(&p) = self.exec_parent.get(&cur) else {
                return false;
            };
            cur = p;
        }
        false
    }
}

#[derive(Clone)]
struct WriteLogData {
    sgpr: [bool; 128],
    vgpr: [bool; 256],
    scc: bool,
    lanes: HashSet<(u8, u8)>,
}

#[derive(Clone)]
struct WriteLog(Box<WriteLogData>);

impl std::ops::Deref for WriteLog {
    type Target = WriteLogData;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for WriteLog {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Default for WriteLog {
    fn default() -> Self {
        Self(Box::new(WriteLogData {
            sgpr: [false; 128],
            vgpr: [false; 256],
            scc: false,
            lanes: HashSet::new(),
        }))
    }
}

impl WriteLog {
    fn merge_from(&mut self, other: &Self) {
        for c in 0..128 {
            self.sgpr[c] |= other.sgpr[c];
        }
        for r in 0..256 {
            self.vgpr[r] |= other.vgpr[r];
        }
        self.scc |= other.scc;
        self.lanes.extend(other.lanes.iter().copied());
    }
}

#[derive(Default, Clone)]
struct LocalHalfMeta {
    scc64: HashSet<usize>,
    guarded_waterfalls: HashSet<usize>,
    /// `Region::If` header block indices whose `s_cbranch_vccz`/`s_cbranch_vccnz` tests a
    /// per-half-warp `UniformPredMask` (must test `my_word(vcc) == 0` instead of `(lo|hi) == 0`).
    local_vcc_branches: HashSet<usize>,
}

struct LoopRunCtx {
    entry_guard_depth: u32,
    diverged_exit: bool,
    /// 64-bit SGPR mask pair bases `r` (`s[r:r+1]`) tested by a diverged `MaskPairNz`
    /// loop exit/continue branch (`s_andn2_b64 s[r:r+1], s[r:r+1], exec` + `s_cbranch_scc0/1`).
    zero_mask_regs: Vec<u8>,
    break_states: Vec<HalfState>,
    exit_states: HashMap<u32, Vec<HalfState>>,
    cont_states: Vec<HalfState>,
    writes: WriteLog,
}

struct CoopLocalMeta {
    plan: Wave64Plan,
    live_in: Vec<[bool; 128]>,
    scc_live_in: Vec<bool>,
    lane_slot_idx: HashMap<(u8, u8), usize>,
    lane_live_in: Vec<Vec<bool>>,
    no_lanes_live: Vec<bool>,
}

impl CoopLocalMeta {
    fn new(cfg: &Cfg, plan: Wave64Plan, lane_regs: &HashMap<u8, LaneReg>) -> Self {
        let (live_in, _, scc_live_in, _) = cfg.compute_sgpr_liveness(true, |_, _, _| {});
        let mut lane_slot_idx: HashMap<(u8, u8), usize> = HashMap::new();
        for blk in &cfg.blocks {
            for inst in &blk.insts {
                let name = inst.name().unwrap_or("");
                if matches!(name, "v_readlane_b32" | "v_writelane_b32")
                    && let crate::gfx10::Fields::Valu(v) = inst.fields(true)
                {
                    let reg = if name == "v_readlane_b32" {
                        match v.src.first() {
                            Some(&crate::gfx10::Operand::Vector { reg, .. }) => Some(reg),
                            _ => None,
                        }
                    } else {
                        match v.dst {
                            Some(crate::gfx10::Operand::Vector { reg, .. }) => Some(reg),
                            _ => None,
                        }
                    };
                    if let Some(reg) = reg
                        && let Some(lane) = v
                            .src
                            .get(1)
                            .and_then(|o| super::execflow::const_lane(o, true))
                        && lane_regs.get(&reg).is_some_and(|lr| lr.pure)
                    {
                        let next_i = lane_slot_idx.len();
                        lane_slot_idx.entry((reg, lane)).or_insert(next_i);
                    }
                }
            }
        }
        let n_blks = cfg.blocks.len();
        let n_lanes = lane_slot_idx.len();
        let mut lane_live_in = vec![vec![false; n_lanes]; n_blks];
        if n_lanes > 0 {
            let mut blk_use = vec![vec![false; n_lanes]; n_blks];
            let mut blk_def = vec![vec![false; n_lanes]; n_blks];
            for (bi, blk) in cfg.blocks.iter().enumerate() {
                for inst in &blk.insts {
                    let name = inst.name().unwrap_or("");
                    if name == "v_readlane_b32"
                        && let crate::gfx10::Fields::Valu(v) = inst.fields(true)
                        && let Some(&crate::gfx10::Operand::Vector { reg, .. }) = v.src.first()
                        && let Some(lane) = v
                            .src
                            .get(1)
                            .and_then(|o| super::execflow::const_lane(o, true))
                        && let Some(&idx) = lane_slot_idx.get(&(reg, lane))
                        && !blk_def[bi][idx]
                    {
                        blk_use[bi][idx] = true;
                    } else if name == "v_writelane_b32"
                        && let crate::gfx10::Fields::Valu(v) = inst.fields(true)
                        && let Some(crate::gfx10::Operand::Vector { reg, .. }) = v.dst
                        && let Some(lane) = v
                            .src
                            .get(1)
                            .and_then(|o| super::execflow::const_lane(o, true))
                        && let Some(&idx) = lane_slot_idx.get(&(reg, lane))
                    {
                        blk_def[bi][idx] = true;
                    }
                }
            }
            let succs: Vec<Vec<usize>> = (0..n_blks).map(|b| cfg.successors(b)).collect();
            let mut changed = true;
            while changed {
                changed = false;
                for bi in (0..n_blks).rev() {
                    let mut out_v = vec![false; n_lanes];
                    for &s in &succs[bi] {
                        if s < n_blks {
                            for k in 0..n_lanes {
                                out_v[k] |= lane_live_in[s][k];
                            }
                        }
                    }
                    let mut in_v = vec![false; n_lanes];
                    for k in 0..n_lanes {
                        in_v[k] = blk_use[bi][k] || (out_v[k] && !blk_def[bi][k]);
                    }
                    if in_v != lane_live_in[bi] {
                        lane_live_in[bi] = in_v;
                        changed = true;
                    }
                }
            }
        }
        Self {
            plan,
            live_in,
            scc_live_in,
            lane_slot_idx,
            lane_live_in,
            no_lanes_live: vec![false; n_lanes],
        }
    }

    fn env<'a>(
        &'a self,
        cfg: &'a Cfg,
        lane_regs: &'a HashMap<u8, LaneReg>,
        uniform_rfl: &'a HashSet<usize>,
        exec_in: &'a [super::execflow::ExecState],
    ) -> CoopLocalEnv<'a> {
        CoopLocalEnv {
            cfg,
            plan: &self.plan,
            lane_regs,
            uniform_rfl,
            exec_in,
            live_in: &self.live_in,
            scc_live_in: &self.scc_live_in,
            lane_slot_idx: &self.lane_slot_idx,
            lane_live_in: &self.lane_live_in,
            no_lanes_live: &self.no_lanes_live,
            allow_early_exit: false,
        }
    }
}

#[derive(Clone, Copy)]
struct CoopLocalEnv<'a> {
    cfg: &'a Cfg,
    plan: &'a Wave64Plan,
    lane_regs: &'a HashMap<u8, LaneReg>,
    uniform_rfl: &'a HashSet<usize>,
    exec_in: &'a [super::execflow::ExecState],
    live_in: &'a [[bool; 128]],
    scc_live_in: &'a [bool],
    lane_slot_idx: &'a HashMap<(u8, u8), usize>,
    lane_live_in: &'a [Vec<bool>],
    no_lanes_live: &'a [bool],
    allow_early_exit: bool,
}

impl<'a> CoopLocalEnv<'a> {
    fn exit_reconverges(
        &self,
        state: &HalfState,
        live_sgpr: Option<&[bool; 128]>,
        live_scc: bool,
        live_lanes: Option<&[bool]>,
    ) -> bool {
        if let Some(live) = live_sgpr {
            for c in 0..128 {
                if live[c] && state.sgpr[c] != HalfTaint::Uniform {
                    return false;
                }
            }
        } else if state.sgpr.iter().any(|&t| t != HalfTaint::Uniform) {
            return false;
        }
        if live_scc && state.scc != SccTaint::Uniform {
            return false;
        }
        for (key, &(taint, _, _, _)) in &state.lanes {
            if taint != HalfTaint::Uniform {
                let Some(ll) = live_lanes else {
                    return false;
                };
                if let Some(&idx) = self.lane_slot_idx.get(key)
                    && ll.get(idx).copied().unwrap_or(true)
                {
                    return false;
                }
            }
        }
        true
    }

    fn update_vgpr_uniformity(
        inst: &crate::gfx10::Instruction,
        name: &str,
        fields: &crate::gfx10::Fields,
        state: &mut HalfState,
        tracker: &HalfTracker,
        writes: &mut WriteLog,
    ) {
        use crate::gfx10::{Fields, Operand};
        if is_full32_pure_valu(inst, name)
            && let Fields::Valu(v) = fields
            && v.dpp.is_none()
            && v.sdwa.is_none()
            && let Some(Operand::Vector { reg, dwords }) = v.dst
            && dwords <= 1
        {
            let all_uniform = state.exec_mask_id != 0
                && v.src.iter().all(|o| match *o {
                    Operand::Attr { .. } => false,
                    Operand::Vector { reg: vr, dwords: dw } => {
                        (0..dw.max(1)).all(|k| {
                            let idx = usize::from(vr) + usize::from(k);
                            idx < 256
                                && tracker
                                    .exec_is_subset_of(state.exec_mask_id, state.vgpr_u_exec[idx])
                        })
                    }
                    Operand::Scalar { code, dwords: dw } => (0..dw.max(1)).all(|k| {
                        let c = usize::from(code.saturating_add(k));
                        c >= 128 || state.sgpr[c] == HalfTaint::Uniform
                    }),
                    Operand::Const(251) => {
                        state.sgpr[106] == HalfTaint::Uniform
                            && state.sgpr[107] == HalfTaint::Uniform
                    }
                    Operand::Const(252) => false,
                    Operand::Const(253) => state.scc == SccTaint::Uniform,
                    _ => true,
                });
            state.vgpr_u_exec[usize::from(reg)] = if all_uniform { state.exec_mask_id } else { 0 };
            writes.vgpr[usize::from(reg)] = true;
            return;
        }
        if matches!(
            inst.encoding,
            crate::gfx10::Encoding::Mubuf | crate::gfx10::Encoding::Mtbuf
        ) && name.contains("_load_")
            && !name.contains("_atomic_")
            && let Fields::Buffer {
                data: Some(Operand::Vector { reg, dwords }),
                addr,
                rsrc,
                soffset,
                offen,
                idxen,
                lds,
                tfe,
                cache,
                ..
            } = *fields
            && !lds
            && !tfe
            && !cache.glc
            && !cache.slc
        {
            let sgpr_ok = |op: Operand| match op {
                Operand::Scalar { code, dwords: dw } => (0..dw.max(1)).all(|k| {
                    let c = usize::from(code.saturating_add(k));
                    c >= 128 || state.sgpr[c] == HalfTaint::Uniform
                }),
                Operand::Const(251) => {
                    state.sgpr[106] == HalfTaint::Uniform && state.sgpr[107] == HalfTaint::Uniform
                }
                Operand::Const(252) => false,
                Operand::Const(253) => state.scc == SccTaint::Uniform,
                Operand::Vector { .. } | Operand::Attr { .. } => false,
                _ => true,
            };
            let addr_ok = if offen || idxen {
                match addr {
                    Operand::Vector { reg: ar, dwords: adw } => (0..adw.max(1)).all(|k| {
                        let idx = usize::from(ar) + usize::from(k);
                        idx < 256
                            && tracker
                                .exec_is_subset_of(state.exec_mask_id, state.vgpr_u_exec[idx])
                    }),
                    _ => false,
                }
            } else {
                true
            };
            let all_uniform = state.exec_mask_id != 0
                && matches!(rsrc, Operand::Scalar { .. })
                && sgpr_ok(rsrc)
                && sgpr_ok(soffset)
                && addr_ok;
            for k in 0..dwords.max(1) {
                let r = usize::from(reg) + usize::from(k);
                if r < 256 {
                    state.vgpr_u_exec[r] = if all_uniform { state.exec_mask_id } else { 0 };
                    writes.vgpr[r] = true;
                }
            }
            return;
        }

        if name.starts_with("v_movrel") || name.starts_with("v_swaprel") {
            state.vgpr_u_exec.fill(0);
            writes.vgpr.fill(true);
            return;
        }
        let mut clear_op = |op: &Operand| {
            if let Operand::Vector { reg, dwords } = *op {
                for k in 0..dwords.max(1) {
                    let r = usize::from(reg) + usize::from(k);
                    if r < 256 {
                        state.vgpr_u_exec[r] = 0;
                        writes.vgpr[r] = true;
                    }
                }
            }
        };
        match fields {
            Fields::Valu(v) => {
                if let Some(d) = &v.dst {
                    clear_op(d);
                }
                if name == "v_swap_b32" {
                    for s in &v.src {
                        clear_op(s);
                    }
                }
            }
            Fields::Vintrp { dst, .. } => clear_op(dst),
            Fields::Ds { dst, .. } | Fields::Flat { dst, .. } => {
                if let Some(d) = dst {
                    clear_op(d);
                }
            }
            Fields::Buffer { data, .. } => {
                if let Some(d) = data {
                    clear_op(d);
                }
            }
            Fields::Image { data, .. } => clear_op(data),
            Fields::Sop { .. }
            | Fields::Sopp { .. }
            | Fields::Smem { .. }
            | Fields::Exp { .. } => {}
        }
    }

    fn invalidate_scc_pair_if_written(state: &mut HalfState, c: usize) {
        if let SccTaint::MaskPairNz { reg, .. } = state.scc {
            let r = usize::from(reg);
            if c == r || c == r + 1 {
                state.scc = SccTaint::Divergent;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_inst(
        &self,
        inst: &crate::gfx10::Instruction,
        state: &mut HalfState,
        tracker: &mut HalfTracker,
        writes: &mut WriteLog,
        local_scc64: &mut HashSet<usize>,
        guard_depth: u32,
        allow_waterfall: bool,
        forbid_exec_write: bool,
    ) -> bool {
        use crate::gfx10::{Encoding as E, Fields, Operand};
        let Some(name) = inst.name() else {
            return false;
        };
        if name == "s_barrier"
            || name.starts_with("s_sendmsg")
            || name.starts_with("s_movrel")
            || name.contains("_store_") && matches!(inst.encoding, E::Smem)
            || name.contains("_atomic_") && matches!(inst.encoding, E::Smem)
            || matches!(
                name,
                "ds_append" | "ds_consume" | "s_wqm_b32" | "s_wqm_b64"
            )
        {
            return false;
        }
        if self.plan.needs_lds_sync && classify_lds_op(inst, true) != LdsOp::None {
            return false;
        }

        let fields = inst.fields(true);

        // Any instruction whose effect depends on `EXEC` requires `EXEC` to be an exact mask
        // and, under `guard_depth > 0`, provably zero (`z_depth >= guard_depth`) on the skipped half.
        let is_pure_lane_spill = matches!(name, "v_readlane_b32" | "v_writelane_b32")
            && match &fields {
                Fields::Valu(v) => {
                    let vreg = if name == "v_readlane_b32" {
                        match v.src.first() {
                            Some(Operand::Vector { reg, .. }) => Some(*reg),
                            _ => None,
                        }
                    } else {
                        match v.dst {
                            Some(Operand::Vector { reg, .. }) => Some(reg),
                            _ => None,
                        }
                    };
                    vreg.is_some_and(|r| self.lane_regs.get(&r).is_some_and(|lr| lr.pure))
                        && v.src
                            .get(1)
                            .and_then(|o| super::execflow::const_lane(o, true))
                            .is_some()
                }
                _ => false,
            };
        let is_exec_dependent = !matches!(
            inst.encoding,
            E::Sop1 | E::Sop2 | E::Sopc | E::Sopk | E::Sopp | E::Smem
        ) && !is_pure_lane_spill;
        if is_exec_dependent {
            if !state.sgpr[126].is_exact_mask() || !state.sgpr[127].is_exact_mask() {
                return false;
            }
            let req_depth = guard_depth.max(state.exit_exec_depth);
            if req_depth > 0 && state.z_depth[126].min(state.z_depth[127]) < req_depth {
                return false;
            }
        }

        // Reject `execz` constant reads; tainted `vccz`/`scc` const reads degrade pure SALU to
        // `Divergent` (rejected on non-SALU / `EXEC` writes).
        let is_pure_salu = matches!(
            inst.encoding,
            crate::gfx10::Encoding::Sop1
                | crate::gfx10::Encoding::Sop2
                | crate::gfx10::Encoding::Sopc
                | crate::gfx10::Encoding::Sopk
        );
        let mut const_tainted = false;
        let mut const_waterfall = false;
        let check_consts =
            |ops: &[Operand], st: &HalfState, tainted: &mut bool, wf: &mut bool| -> bool {
                for o in ops {
                    match *o {
                        Operand::Const(252) => return false,
                        Operand::Const(251) => {
                            if st.sgpr[106] != HalfTaint::Uniform
                                || st.sgpr[107] != HalfTaint::Uniform
                            {
                                *tainted = true;
                            }
                        }
                        Operand::Const(253) => {
                            if st.scc == SccTaint::Waterfall && allow_waterfall {
                                *wf = true;
                            } else if st.scc != SccTaint::Uniform {
                                *tainted = true;
                            }
                        }
                        _ => {}
                    }
                }
                true
            };
        match &fields {
            Fields::Sop { src, .. }
                if !check_consts(src, state, &mut const_tainted, &mut const_waterfall) =>
            {
                return false;
            }
            Fields::Valu(v)
                if !check_consts(&v.src, state, &mut const_tainted, &mut const_waterfall) =>
            {
                return false;
            }
            _ => {}
        }
        if const_tainted && !is_pure_salu {
            return false;
        }

        // `v_readfirstlane_b32` outside waterfall loops is permitted if proven wave-uniform at
        // `EXEC == ALL` (`uniform_rfl`) OR if its source VGPR is proven wave-uniform across all
        // active lanes (`vgpr_u_exec`) and `my_exec != 0` on every reaching half (`exec_known_nz`).
        if name == "v_readfirstlane_b32" {
            let is_uniform_here = self.uniform_rfl.contains(&inst.offset)
                || (state.exec_known_nz
                    && state.exec_mask_id != 0
                    && matches!(
                        &fields,
                        Fields::Valu(v)
                            if matches!(
                                v.src.first(),
                                Some(Operand::Vector { reg, .. })
                                    if tracker.exec_is_subset_of(
                                        state.exec_mask_id,
                                        state.vgpr_u_exec[usize::from(*reg)],
                                    )
                            )
                    ));
            if !is_uniform_here {
                return false;
            }
            if let Fields::Valu(v) = &fields
                && let Some(Operand::Scalar { code, .. }) = v.dst
            {
                let c = usize::from(code);
                if c >= 126 {
                    return false;
                }
                state.sgpr[c] = HalfTaint::Uniform;
                state.parity[c] = (c & 1) as u8;
                state.z_depth[c] = 0;
                state.val_id[c] = tracker.fresh();
                state.uniform_bool_mask[c] = false;
                state.known_nz[c] = false;
                state.const_val[c] = None;
                state.bool01[c] = false;
                Self::invalidate_scc_pair_if_written(state, c);
                writes.sgpr[c] = true;
            }
            return true;
        }

        if name == "v_readlane_b32" {
            let Fields::Valu(v) = &fields else {
                return false;
            };
            let Operand::Vector { reg, .. } = v.src[0] else {
                return false;
            };
            let Some(lane) = super::execflow::const_lane(&v.src[1], true) else {
                return false;
            };
            if !self.lane_regs.get(&reg).is_some_and(|lr| lr.pure) {
                return false;
            }
            if let Some(Operand::Scalar { code, .. }) = v.dst {
                let c = usize::from(code);
                if c >= 126 {
                    return false;
                }
                let (t, parity, zd, vid) = state
                    .lanes
                    .get(&(reg, lane))
                    .copied()
                    .unwrap_or((HalfTaint::Uniform, (c & 1) as u8, 0, 0));
                if t == HalfTaint::Waterfall && !allow_waterfall {
                    return false;
                }
                state.sgpr[c] = t;
                state.parity[c] = if matches!(
                    t,
                    HalfTaint::Mask | HalfTaint::UniformPredMask(_) | HalfTaint::MaskIfExec(_)
                ) {
                    parity
                } else {
                    (c & 1) as u8
                };
                state.z_depth[c] = zd;
                state.val_id[c] = vid;
                state.uniform_bool_mask[c] = false;
                state.known_nz[c] = false;
                state.const_val[c] = None;
                state.bool01[c] = false;
                Self::invalidate_scc_pair_if_written(state, c);
                writes.sgpr[c] = true;
            }
            return true;
        }
        if name == "v_writelane_b32"
            && let Fields::Valu(v) = &fields
            && let Some(Operand::Vector { reg, .. }) = v.dst
            && let Some(lane) = super::execflow::const_lane(&v.src[1], true)
            && self.lane_regs.get(&reg).is_some_and(|lr| lr.pure)
        {
            let entry = match v.src[0] {
                Operand::Scalar { code, .. } => {
                    let c = usize::from(code & 0x7F);
                    if c >= 128 {
                        (HalfTaint::Uniform, 0, 0, 0)
                    } else {
                        if state.val_id[c] == 0
                            && (state.sgpr[c].is_exact_mask()
                                || matches!(state.sgpr[c], HalfTaint::UniformPredBool(_)))
                        {
                            state.val_id[c] = tracker.fresh();
                        }
                        (state.sgpr[c], state.parity[c], state.z_depth[c], state.val_id[c])
                    }
                }
                Operand::Const(128) | Operand::Literal(0) => (HalfTaint::Uniform, 0, u32::MAX, 0),
                _ => (HalfTaint::Uniform, 0, 0, 0),
            };
            state.lanes.insert((reg, lane), entry);
            writes.lanes.insert((reg, lane));
            state.vgpr_u_exec[usize::from(reg)] = 0;
            writes.vgpr[usize::from(reg)] = true;
            return true;
        }

        if name.starts_with("v_cmpx_") {
            if forbid_exec_write {
                return false;
            }
            let Fields::Valu(v) = &fields else {
                return false;
            };
            for s in &v.src {
                if let Operand::Scalar { code, dwords } = *s {
                    for k in 0..dwords.max(1) {
                        let c = usize::from(code.saturating_add(k));
                        if c < 128 {
                            match state.sgpr[c] {
                                HalfTaint::Uniform => {}
                                HalfTaint::Waterfall if allow_waterfall => {}
                                _ => return false,
                            }
                        }
                    }
                }
            }
            let zd = state.z_depth[126].min(state.z_depth[127]);
            if guard_depth > 0 && zd < guard_depth {
                return false;
            }
            state.sgpr[126] = HalfTaint::Mask;
            state.sgpr[127] = HalfTaint::Mask;
            state.z_depth[126] = zd;
            state.z_depth[127] = zd;
            state.uniform_bool_mask[126] = false;
            state.uniform_bool_mask[127] = false;
            state.known_nz[126] = false;
            state.known_nz[127] = false;
            state.const_val[126] = None;
            state.const_val[127] = None;
            state.exec_known_nz = false;
            tracker.narrow_exec(state);
            writes.sgpr[126] = true;
            writes.sgpr[127] = true;
            if let Some(Operand::Scalar { code, .. }) = v.dst {
                let dc = usize::from(code);
                if dc < 125 {
                    state.sgpr[dc] = HalfTaint::Mask;
                    state.parity[dc] = (dc & 1) as u8;
                    state.z_depth[dc] = zd;
                    state.val_id[dc] = state.val_id[126];
                    state.uniform_bool_mask[dc] = false;
                    state.known_nz[dc] = false;
                    state.const_val[dc] = None;
                    Self::invalidate_scc_pair_if_written(state, dc);
                    writes.sgpr[dc] = true;
                    state.sgpr[dc + 1] = HalfTaint::Mask;
                    state.parity[dc + 1] = ((dc + 1) & 1) as u8;
                    state.z_depth[dc + 1] = zd;
                    state.val_id[dc + 1] = state.val_id[127];
                    state.uniform_bool_mask[dc + 1] = false;
                    state.known_nz[dc + 1] = false;
                    state.const_val[dc + 1] = None;
                    Self::invalidate_scc_pair_if_written(state, dc + 1);
                    writes.sgpr[dc + 1] = true;
                }
            }
            return true;
        }

        if let Some(d) = non_exec_ballot_dst(&fields, name) {
            let Fields::Valu(v) = &fields else {
                return false;
            };
            let has_carry_in = super::execflow::lane_mask_bit_src(&fields, name).is_some();
            let data_n = if has_carry_in {
                v.src.len().min(2)
            } else {
                v.src.len()
            };
            for s in &v.src[..data_n] {
                if let Operand::Scalar { code, dwords } = *s {
                    for k in 0..dwords.max(1) {
                        let c = usize::from(code.saturating_add(k));
                        if c < 128 {
                            match state.sgpr[c] {
                                HalfTaint::Uniform => {}
                                HalfTaint::Waterfall if allow_waterfall => {}
                                _ => return false,
                            }
                        }
                    }
                }
            }
            if has_carry_in && let Some(op) = v.src.get(2) {
                let t = state.op64_taint(op);
                let ok = t.is_exact_mask()
                    || matches!(
                        t,
                        HalfTaint::MaskIfExec(e) if tracker.exec_is_subset_of(state.exec_mask_id, e)
                    );
                if !ok {
                    return false;
                }
            }
            let is_scalar_only = name.starts_with("v_cmp_")
                && v.dpp.is_none()
                && v.sdwa.is_none()
                && v.src
                    .iter()
                    .all(|o| !matches!(o, Operand::Vector { .. } | Operand::Attr { .. }));
            let pred_uniform = name.starts_with("v_cmp_")
                && v.dpp.is_none()
                && v.sdwa.is_none()
                && (is_scalar_only || state.exec_mask_id != 0)
                && v.src.iter().all(|o| match *o {
                    Operand::Attr { .. } => false,
                    Operand::Vector { reg, dwords } => (0..dwords.max(1)).all(|k| {
                        let r = usize::from(reg) + usize::from(k);
                        r < 256
                            && tracker.exec_is_subset_of(state.exec_mask_id, state.vgpr_u_exec[r])
                    }),
                    Operand::Scalar { code, dwords } => (0..dwords.max(1)).all(|k| {
                        let c = usize::from(code.saturating_add(k));
                        c >= 128 || state.sgpr[c] == HalfTaint::Uniform
                    }),
                    _ => true,
                });
            let out_t = if is_scalar_only
                && pred_uniform
                && state.sgpr[126] == HalfTaint::Uniform
                && state.sgpr[127] == HalfTaint::Uniform
            {
                HalfTaint::Uniform
            } else if pred_uniform && state.exec_mask_id != 0 {
                HalfTaint::UniformPredMask(state.exec_mask_id)
            } else {
                HalfTaint::Mask
            };
            let dc = usize::from(d);
            let zd = if name.starts_with("v_cmp_") {
                state.z_depth[126].min(state.z_depth[127])
            } else {
                0
            };
            let zwz = if name.starts_with("v_cmp_") {
                state.val_id[126]
            } else {
                0
            };
            state.sgpr[dc] = out_t;
            state.parity[dc] = (dc & 1) as u8;
            state.z_depth[dc] = zd;
            state.val_id[dc] = tracker.fresh();
            state.uniform_bool_mask[dc] = false;
            state.known_nz[dc] = false;
            state.const_val[dc] = None;
            state.bool01[dc] = false;
            state.eq_when_zero[dc] = (0, 0);
            state.zero_when_zero[dc] = zwz;
            Self::invalidate_scc_pair_if_written(state, dc);
            writes.sgpr[dc] = true;
            if dc + 1 < 126 {
                state.sgpr[dc + 1] = out_t;
                state.parity[dc + 1] = ((dc + 1) & 1) as u8;
                state.z_depth[dc + 1] = zd;
                state.val_id[dc + 1] = tracker.fresh();
                state.uniform_bool_mask[dc + 1] = false;
                state.known_nz[dc + 1] = false;
                state.const_val[dc + 1] = None;
                state.bool01[dc + 1] = false;
                state.eq_when_zero[dc + 1] = (0, 0);
                state.zero_when_zero[dc + 1] = zwz;
                Self::invalidate_scc_pair_if_written(state, dc + 1);
                writes.sgpr[dc + 1] = true;
            }
            Self::update_vgpr_uniformity(inst, name, &fields, state, tracker, writes);
            return true;
        }

        if super::execflow::lane_mask_bit_src(&fields, name).is_some()
            && let Fields::Valu(v) = &fields
        {
            let mask_ok = |t: HalfTaint, st: &HalfState| {
                t.is_exact_mask()
                    || matches!(
                        t,
                        HalfTaint::MaskIfExec(e) if tracker.exec_is_subset_of(st.exec_mask_id, e)
                    )
            };
            let data_srcs = if name.starts_with("v_div_fmas_") {
                if !mask_ok(state.sgpr[106], state) || !mask_ok(state.sgpr[107], state) {
                    return false;
                }
                v.src.as_slice()
            } else {
                if let Some(m) = v.src.get(2)
                    && !mask_ok(state.op64_taint(m), state)
                {
                    return false;
                }
                &v.src[..v.src.len().min(2)]
            };
            for s in data_srcs {
                if let Operand::Scalar { code, dwords } = *s {
                    for k in 0..dwords.max(1) {
                        let c = usize::from(code.saturating_add(k));
                        if c < 128 {
                            match state.sgpr[c] {
                                HalfTaint::Uniform => {}
                                HalfTaint::Waterfall if allow_waterfall => {}
                                _ => return false,
                            }
                        }
                    }
                }
            }
            Self::update_vgpr_uniformity(inst, name, &fields, state, tracker, writes);
            return true;
        }

        if (matches!(name, "s_mov_b64" | "s_cmov_b64" | "s_cselect_b64")
            || is_safe_mask_b64_bitwise(name))
            && let Fields::Sop { dst, src, .. } = &fields
        {
            let dst_c = match *dst {
                Some(Operand::Scalar { code, .. }) => usize::from(code & 0x7F),
                _ => 128,
            };
            let is_saveexec = name.ends_with("_saveexec_b64");
            let is_wrexec = name.ends_with("_wrexec_b64");
            if (is_saveexec || is_wrexec || dst_c >= 126) && forbid_exec_write {
                return false;
            }
            if inst_reads_scc(&fields, name) && state.scc != SccTaint::Uniform {
                if dst_c < 126 {
                    state.sgpr[dst_c] = HalfTaint::Divergent;
                    state.z_depth[dst_c] = 0;
                    state.val_id[dst_c] = 0;
                    state.uniform_bool_mask[dst_c] = false;
                    state.known_nz[dst_c] = false;
                    state.const_val[dst_c] = None;
                    Self::invalidate_scc_pair_if_written(state, dst_c);
                    writes.sgpr[dst_c] = true;
                    if dst_c + 1 < 126 {
                        state.sgpr[dst_c + 1] = HalfTaint::Divergent;
                        state.z_depth[dst_c + 1] = 0;
                        state.val_id[dst_c + 1] = 0;
                        state.uniform_bool_mask[dst_c + 1] = false;
                        state.known_nz[dst_c + 1] = false;
                        state.const_val[dst_c + 1] = None;
                        Self::invalidate_scc_pair_if_written(state, dst_c + 1);
                        writes.sgpr[dst_c + 1] = true;
                    }
                    return true;
                }
                return false;
            }
            let is_exec_op = |op: &Operand| {
                matches!(*op, Operand::Scalar { code, .. } if (code & 0x7F) == 126)
            };

            if is_saveexec {
                let Some(s0) = src.first() else {
                    return false;
                };
                let old_t = state.sgpr[126].join(state.sgpr[127]);
                let old_z = state.z_depth[126].min(state.z_depth[127]);
                let (mut old_v0, mut old_v1) = (state.val_id[126], state.val_id[127]);
                if old_v0 == 0 {
                    old_v0 = tracker.fresh();
                }
                if old_v1 == 0 {
                    old_v1 = tracker.fresh();
                }
                let old_nz = state.exec_known_nz;
                let s0_t = state.op64_taint(s0);
                let s0_z = state.op64_zdepth(s0);
                let new_t = if matches!(
                    s0_t,
                    HalfTaint::MaskIfExec(e) if tracker.exec_is_subset_of(state.exec_mask_id, e)
                ) && matches!(name, "s_and_saveexec_b64" | "s_andn1_saveexec_b64")
                    && old_t.is_exact_mask()
                {
                    HalfTaint::Mask
                } else if let Some(t) = old_t.combine_mask(s0_t) {
                    if matches!(t, HalfTaint::MaskIfExec(_)) {
                        return false;
                    }
                    t
                } else {
                    return false;
                };
                let new_z = match name {
                    "s_and_saveexec_b64" => old_z.max(s0_z),
                    "s_andn1_saveexec_b64" => old_z,
                    "s_andn2_saveexec_b64" => s0_z,
                    "s_or_saveexec_b64" | "s_xor_saveexec_b64" => old_z.min(s0_z),
                    _ => 0,
                };
                if dst_c < 126 {
                    state.sgpr[dst_c] = old_t;
                    state.parity[dst_c] = (dst_c & 1) as u8;
                    state.z_depth[dst_c] = old_z;
                    state.val_id[dst_c] = old_v0;
                    state.uniform_bool_mask[dst_c] = false;
                    state.known_nz[dst_c] = old_nz;
                    state.const_val[dst_c] = state.const_val[126];
                    writes.sgpr[dst_c] = true;
                    if dst_c + 1 < 126 {
                        state.sgpr[dst_c + 1] = old_t;
                        state.parity[dst_c + 1] = ((dst_c + 1) & 1) as u8;
                        state.z_depth[dst_c + 1] = old_z;
                        state.val_id[dst_c + 1] = old_v1;
                        state.uniform_bool_mask[dst_c + 1] = false;
                        state.known_nz[dst_c + 1] = old_nz;
                        state.const_val[dst_c + 1] = state.const_val[127];
                        writes.sgpr[dst_c + 1] = true;
                    }
                }
                state.sgpr[126] = new_t;
                state.sgpr[127] = new_t;
                state.z_depth[126] = new_z;
                state.z_depth[127] = new_z;
                state.uniform_bool_mask[126] = false;
                state.uniform_bool_mask[127] = false;
                state.known_nz[126] = false;
                state.known_nz[127] = false;
                state.const_val[126] = None;
                state.const_val[127] = None;
                state.exec_known_nz = false;
                if matches!(name, "s_and_saveexec_b64" | "s_andn1_saveexec_b64") {
                    tracker.narrow_exec(state);
                } else {
                    tracker.set_exec_mask_id(state, 0, 0);
                }
                writes.sgpr[126] = true;
                writes.sgpr[127] = true;
                writes.scc = true;
                if new_t != HalfTaint::Uniform {
                    local_scc64.insert(inst.offset);
                    state.scc = SccTaint::MaskExecNz;
                } else {
                    state.scc = SccTaint::Uniform;
                }
                return true;
            }

            if is_wrexec {
                let Some(s0) = src.first() else {
                    return false;
                };
                let old_t = state.sgpr[126].join(state.sgpr[127]);
                let old_z = state.z_depth[126].min(state.z_depth[127]);
                let s0_t = state.op64_taint(s0);
                let s0_z = state.op64_zdepth(s0);
                let Some(new_t) = old_t.combine_mask(s0_t) else {
                    return false;
                };
                if matches!(new_t, HalfTaint::MaskIfExec(_)) {
                    return false;
                }
                let new_z = if name == "s_andn1_wrexec_b64" {
                    old_z
                } else {
                    s0_z
                };
                if name == "s_andn1_wrexec_b64" {
                    tracker.narrow_exec(state);
                } else {
                    tracker.set_exec_mask_id(state, 0, 0);
                }
                let (e0, e1) = (state.val_id[126], state.val_id[127]);
                if dst_c < 126 {
                    state.sgpr[dst_c] = new_t;
                    state.parity[dst_c] = (dst_c & 1) as u8;
                    state.z_depth[dst_c] = new_z;
                    state.val_id[dst_c] = e0;
                    state.uniform_bool_mask[dst_c] = false;
                    state.known_nz[dst_c] = false;
                    state.const_val[dst_c] = None;
                    writes.sgpr[dst_c] = true;
                    if dst_c + 1 < 126 {
                        state.sgpr[dst_c + 1] = new_t;
                        state.parity[dst_c + 1] = ((dst_c + 1) & 1) as u8;
                        state.z_depth[dst_c + 1] = new_z;
                        state.val_id[dst_c + 1] = e1;
                        state.uniform_bool_mask[dst_c + 1] = false;
                        state.known_nz[dst_c + 1] = false;
                        state.const_val[dst_c + 1] = None;
                        writes.sgpr[dst_c + 1] = true;
                    }
                }
                state.sgpr[126] = new_t;
                state.sgpr[127] = new_t;
                state.z_depth[126] = new_z;
                state.z_depth[127] = new_z;
                state.uniform_bool_mask[126] = false;
                state.uniform_bool_mask[127] = false;
                state.known_nz[126] = false;
                state.known_nz[127] = false;
                state.const_val[126] = None;
                state.const_val[127] = None;
                state.exec_known_nz = false;
                writes.sgpr[126] = true;
                writes.sgpr[127] = true;
                writes.scc = true;
                if new_t != HalfTaint::Uniform {
                    local_scc64.insert(inst.offset);
                    state.scc = SccTaint::MaskExecNz;
                } else {
                    state.scc = SccTaint::Uniform;
                }
                return true;
            }

            let Some(s0) = src.first() else {
                return false;
            };
            let t0 = state.op64_taint(s0);
            let z0 = state.op64_zdepth(s0);
            let ubm0 = state.op64_is_uniform_bool_mask(s0);
            let nz0 = state.op64_known_nz(s0);
            let (mut s0_v0, mut s0_v1) = state.op64_val_ids(s0);
            if name == "s_mov_b64"
                && let Operand::Scalar { code, dwords } = *s0
            {
                let sc = usize::from(code & 0x7F);
                if sc < 127 && sc != dst_c && dwords >= 2 {
                    if s0_v0 == 0 {
                        s0_v0 = tracker.fresh();
                        state.val_id[sc] = s0_v0;
                    }
                    if s0_v1 == 0 {
                        s0_v1 = tracker.fresh();
                        state.val_id[sc + 1] = s0_v1;
                    }
                }
            }
            let cur_eid = state.exec_mask_id;
            let cur_exec_vid = state.val_id[126];
            let mut copy_ids: Option<(u32, u32)> = None;
            let mut res_ubm = false;
            let mut res_nz = false;
            let mut res_eq_zero: [(u32, u32); 2] = [(0, 0); 2];
            let mut res_zwz: [u32; 2] = [0; 2];
            let (res_t, res_z) = match name {
                "s_mov_b64" => {
                    if t0.is_exact_mask()
                        || matches!(t0, HalfTaint::MaskIfExec(e) if e != 0 && dst_c < 126)
                    {
                        copy_ids = Some((s0_v0, s0_v1));
                        res_ubm = ubm0;
                        res_nz = nz0;
                        (t0, z0)
                    } else if dst_c < 126 {
                        copy_ids = Some((s0_v0, s0_v1));
                        if t0 == HalfTaint::Waterfall && allow_waterfall {
                            (HalfTaint::Waterfall, 0)
                        } else {
                            (HalfTaint::Divergent, 0)
                        }
                    } else {
                        return false;
                    }
                }
                "s_cmov_b64" => {
                    let old_t = if dst_c < 127 {
                        state.sgpr[dst_c].join(state.sgpr[dst_c + 1])
                    } else {
                        HalfTaint::Uniform
                    };
                    let old_z = if dst_c < 127 {
                        state.z_depth[dst_c].min(state.z_depth[dst_c + 1])
                    } else {
                        0
                    };
                    let old_ubm = dst_c < 127
                        && state.sgpr[dst_c] == HalfTaint::Uniform
                        && state.uniform_bool_mask[dst_c]
                        && state.sgpr[dst_c + 1] == HalfTaint::Uniform
                        && state.uniform_bool_mask[dst_c + 1];
                    if let Some(t) = old_t.combine_mask(t0) {
                        if matches!(
                            t,
                            HalfTaint::MaskIfExec(e) if !tracker.exec_is_subset_of(cur_eid, e)
                        ) {
                            if dst_c < 126 {
                                (HalfTaint::Divergent, 0)
                            } else {
                                return false;
                            }
                        } else {
                            res_ubm = t == HalfTaint::Uniform && old_ubm && ubm0;
                            (t, old_z.min(z0))
                        }
                    } else if dst_c < 126 {
                        (HalfTaint::Divergent, 0)
                    } else {
                        return false;
                    }
                }
                "s_cselect_b64" => {
                    let Some(s1) = src.get(1) else {
                        return false;
                    };
                    let t1 = state.op64_taint(s1);
                    let z1 = state.op64_zdepth(s1);
                    let ubm1 = state.op64_is_uniform_bool_mask(s1);
                    if let Some(t) = t0.combine_mask(t1) {
                        if matches!(
                            t,
                            HalfTaint::MaskIfExec(e) if !tracker.exec_is_subset_of(cur_eid, e)
                        ) {
                            if dst_c < 126 {
                                (HalfTaint::Divergent, 0)
                            } else {
                                return false;
                            }
                        } else {
                            res_ubm = t == HalfTaint::Uniform && ubm0 && ubm1;
                            (t, z0.min(z1))
                        }
                    } else if dst_c < 126 {
                        (HalfTaint::Divergent, 0)
                    } else {
                        return false;
                    }
                }
                "s_not_b64" => {
                    if t0.is_exact_mask() {
                        res_ubm = t0 == HalfTaint::Uniform && ubm0;
                        (
                            if t0 == HalfTaint::Uniform {
                                HalfTaint::Uniform
                            } else {
                                HalfTaint::Mask
                            },
                            0,
                        )
                    } else if matches!(
                        t0,
                        HalfTaint::MaskIfExec(e) if tracker.exec_is_subset_of(cur_eid, e)
                    ) {
                        (t0, 0)
                    } else if dst_c < 126 {
                        (HalfTaint::Divergent, 0)
                    } else {
                        return false;
                    }
                }
                _ => {
                    let Some(s1) = src.get(1) else {
                        return false;
                    };
                    let t1 = state.op64_taint(s1);
                    let z1 = state.op64_zdepth(s1);
                    let ubm1 = state.op64_is_uniform_bool_mask(s1);
                    let nz1 = state.op64_known_nz(s1);
                    let s0_is_cur = matches!(
                        t0,
                        HalfTaint::MaskIfExec(e) if tracker.exec_is_subset_of(cur_eid, e)
                    );
                    let s1_is_cur = matches!(
                        t1,
                        HalfTaint::MaskIfExec(e) if tracker.exec_is_subset_of(cur_eid, e)
                    );
                    let sanitized = match name {
                        "s_and_b64" | "s_nand_b64" => {
                            (s0_is_cur && is_exec_op(s1)) || (s1_is_cur && is_exec_op(s0))
                        }
                        "s_orn2_b64" => s0_is_cur && is_exec_op(s1),
                        "s_andn2_b64" => is_exec_op(s0) && s1_is_cur,
                        _ => false,
                    };
                    let upm_out: Option<u32> = match name {
                        "s_and_b64" => match (t0, t1) {
                            (HalfTaint::UniformPredMask(e0), _) if ubm1 => Some(e0),
                            (_, HalfTaint::UniformPredMask(e1)) if ubm0 => Some(e1),
                            (HalfTaint::UniformPredMask(e0), _)
                                if is_exec_op(s1) && tracker.exec_is_subset_of(cur_eid, e0) =>
                            {
                                Some(cur_eid)
                            }
                            (_, HalfTaint::UniformPredMask(e1))
                                if is_exec_op(s0) && tracker.exec_is_subset_of(cur_eid, e1) =>
                            {
                                Some(cur_eid)
                            }
                            _ if cur_eid != 0
                                && ((ubm0 && is_exec_op(s1)) || (ubm1 && is_exec_op(s0))) =>
                            {
                                Some(cur_eid)
                            }
                            (HalfTaint::UniformPredMask(e0), HalfTaint::UniformPredMask(e1))
                                if e0 != 0 && e0 == e1 =>
                            {
                                Some(e0)
                            }
                            _ => None,
                        },
                        "s_andn2_b64" => match (t0, t1) {
                            (HalfTaint::UniformPredMask(e0), _) if ubm1 => Some(e0),
                            (_, HalfTaint::UniformPredMask(e1))
                                if is_exec_op(s0) && tracker.exec_is_subset_of(cur_eid, e1) =>
                            {
                                Some(cur_eid)
                            }
                            _ if cur_eid != 0 && is_exec_op(s0) && ubm1 => Some(cur_eid),
                            (HalfTaint::UniformPredMask(e0), HalfTaint::UniformPredMask(e1))
                                if e0 != 0 && e0 == e1 =>
                            {
                                Some(e0)
                            }
                            _ => None,
                        },
                        "s_or_b64" | "s_xor_b64" => match (t0, t1) {
                            (HalfTaint::UniformPredMask(e0), HalfTaint::UniformPredMask(e1))
                                if e0 != 0 && e0 == e1 =>
                            {
                                Some(e0)
                            }
                            _ => None,
                        },
                        _ => None,
                    };
                    let t = if sanitized {
                        HalfTaint::Mask
                    } else if let Some(eid) = upm_out {
                        HalfTaint::UniformPredMask(eid)
                    } else if name == "s_andn2_b64"
                        && dst_c < 126
                        && is_exec_op(s1)
                        && cur_eid != 0
                        && t1.is_exact_mask()
                        && !t0.is_exact_mask()
                    {
                        if let HalfTaint::MaskIfExec(e0) = t0
                            && tracker.exec_is_subset_of(cur_eid, e0)
                        {
                            HalfTaint::MaskIfExec(e0)
                        } else {
                            HalfTaint::MaskIfExec(cur_eid)
                        }
                    } else if let Some(c) = t0.combine_mask(t1) {
                        if matches!(
                            c,
                            HalfTaint::MaskIfExec(e) if !tracker.exec_is_subset_of(cur_eid, e)
                        ) {
                            if dst_c < 126 {
                                HalfTaint::Divergent
                            } else {
                                return false;
                            }
                        } else {
                            c
                        }
                    } else if dst_c < 126 {
                        HalfTaint::Divergent
                    } else {
                        return false;
                    };
                    res_ubm = t == HalfTaint::Uniform && ubm0 && ubm1;
                    res_nz = name == "s_or_b64" && (nz0 || nz1);
                    let mask_or_if_exec = |mt: HalfTaint| {
                        mt.is_exact_mask()
                            || matches!(
                                mt,
                                HalfTaint::MaskIfExec(e) if tracker.exec_is_subset_of(cur_eid, e)
                            )
                    };
                    if mask_or_if_exec(t) {
                        let s0_eq = match *s0 {
                            Operand::Scalar { code, .. } => {
                                let sc = usize::from(code & 0x7F);
                                if sc < 127 {
                                    [state.eq_when_zero[sc], state.eq_when_zero[sc + 1]]
                                } else {
                                    [(0, 0); 2]
                                }
                            }
                            _ => [(0, 0); 2],
                        };
                        let s1_eq = match *s1 {
                            Operand::Scalar { code, .. } => {
                                let sc = usize::from(code & 0x7F);
                                if sc < 127 {
                                    [state.eq_when_zero[sc], state.eq_when_zero[sc + 1]]
                                } else {
                                    [(0, 0); 2]
                                }
                            }
                            _ => [(0, 0); 2],
                        };
                        let op_zwz = |op: &Operand| match *op {
                            Operand::Scalar { code, .. } => {
                                let sc = usize::from(code & 0x7F);
                                if sc == 126 {
                                    [cur_exec_vid, cur_exec_vid]
                                } else if sc < 127 {
                                    [state.zero_when_zero[sc], state.zero_when_zero[sc + 1]]
                                } else {
                                    [0, 0]
                                }
                            }
                            _ => [0, 0],
                        };
                        let s0_z = op_zwz(s0);
                        let s1_z = op_zwz(s1);
                        if matches!(name, "s_andn2_b64" | "s_or_b64" | "s_xor_b64")
                            && s1_z[0] != 0
                            && s1_z[0] == s1_z[1]
                            && mask_or_if_exec(t0)
                        {
                            let mvid = s1_z[0];
                            if s0_eq[0].0 == mvid && s0_eq[1].0 == mvid {
                                res_eq_zero = s0_eq;
                            } else if s0_v0 != 0 && s0_v1 != 0 {
                                res_eq_zero = [(mvid, s0_v0), (mvid, s0_v1)];
                            }
                        } else if matches!(name, "s_or_b64" | "s_xor_b64")
                            && s0_z[0] != 0
                            && s0_z[0] == s0_z[1]
                            && mask_or_if_exec(t1)
                        {
                            let mvid = s0_z[0];
                            let (s1_v0, s1_v1) = state.op64_val_ids(s1);
                            if s1_eq[0].0 == mvid && s1_eq[1].0 == mvid {
                                res_eq_zero = s1_eq;
                            } else if s1_v0 != 0 && s1_v1 != 0 {
                                res_eq_zero = [(mvid, s1_v0), (mvid, s1_v1)];
                            }
                        }
                        if name == "s_and_b64" {
                            for k in 0..2 {
                                res_zwz[k] = if s0_z[k] != 0 { s0_z[k] } else { s1_z[k] };
                            }
                        } else if name == "s_andn2_b64" {
                            res_zwz = s0_z;
                        } else if matches!(name, "s_or_b64" | "s_xor_b64") {
                            for k in 0..2 {
                                res_zwz[k] = if s0_z[k] != 0 && s0_z[k] == s1_z[k] {
                                    s0_z[k]
                                } else {
                                    0
                                };
                            }
                        }
                    }
                    let z = match name {
                        "s_and_b64" => z0.max(z1),
                        "s_andn2_b64" => z0,
                        "s_or_b64" | "s_xor_b64" => z0.min(z1),
                        _ => 0,
                    };
                    (t, z)
                }
            };
            let prev_exec_nz = state.exec_known_nz;
            if dst_c == 126 {
                if !res_t.is_exact_mask() {
                    return false;
                }
                state.exec_known_nz = res_nz;
                state.known_nz[126] = res_nz;
                state.known_nz[127] = res_nz;
                let is_narrow = match name {
                    "s_and_b64" => is_exec_op(s0) || src.get(1).is_some_and(is_exec_op),
                    "s_andn2_b64" => is_exec_op(s0),
                    _ => false,
                };
                if is_narrow {
                    tracker.narrow_exec(state);
                } else if let Some((v0, v1)) = copy_ids {
                    tracker.set_exec_mask_id(state, v0, v1);
                } else {
                    tracker.set_exec_mask_id(state, 0, 0);
                }
            }
            let (res_cv0, res_cv1) = if name == "s_mov_b64" {
                match *s0 {
                    Operand::Const(128) | Operand::Literal(0) => (Some(0), Some(0)),
                    Operand::Const(193) => (Some(0xFFFF_FFFF), Some(0xFFFF_FFFF)),
                    Operand::Scalar { code, .. } => {
                        let sc = usize::from(code & 0x7F);
                        if sc < 127 {
                            (state.const_val[sc], state.const_val[sc + 1])
                        } else {
                            (None, None)
                        }
                    }
                    _ => (None, None),
                }
            } else {
                (None, None)
            };
            if dst_c < 127 {
                state.sgpr[dst_c] = res_t;
                state.sgpr[dst_c + 1] = res_t;
                state.parity[dst_c] = (dst_c & 1) as u8;
                state.parity[dst_c + 1] = ((dst_c + 1) & 1) as u8;
                state.z_depth[dst_c] = res_z;
                state.z_depth[dst_c + 1] = res_z;
                state.uniform_bool_mask[dst_c] = res_ubm;
                state.uniform_bool_mask[dst_c + 1] = res_ubm;
                state.eq_when_zero[dst_c] = res_eq_zero[0];
                state.eq_when_zero[dst_c + 1] = res_eq_zero[1];
                state.zero_when_zero[dst_c] = res_zwz[0];
                state.zero_when_zero[dst_c + 1] = res_zwz[1];
                state.const_val[dst_c] = res_cv0;
                state.const_val[dst_c + 1] = res_cv1;
                state.bool01[dst_c] = matches!(res_cv0, Some(0 | 1));
                state.bool01[dst_c + 1] = matches!(res_cv1, Some(0 | 1));
                if dst_c < 126 {
                    let (v0, v1) = copy_ids.unwrap_or_else(|| (tracker.fresh(), tracker.fresh()));
                    if matches!(name, "s_and_b64" | "s_andn2_b64") && v0 != 0 {
                        let parent_vid = if s0_v0 != 0 {
                            s0_v0
                        } else if name == "s_and_b64" {
                            src.get(1).map_or(0, |s1| state.op64_val_ids(s1).0)
                        } else {
                            0
                        };
                        if parent_vid != 0 && parent_vid != v0 {
                            tracker.exec_parent.insert(v0, parent_vid);
                        }
                    }
                    state.val_id[dst_c] = v0;
                    state.val_id[dst_c + 1] = v1;
                    state.known_nz[dst_c] = res_nz;
                    state.known_nz[dst_c + 1] = res_nz;
                }
                writes.sgpr[dst_c] = true;
                writes.sgpr[dst_c + 1] = true;
            }
            if inst_writes_scc(name) {
                writes.scc = true;
                state.scc_bool_vid = 0;
                if res_t == HalfTaint::Uniform {
                    state.scc = SccTaint::Uniform;
                } else if dst_c < 126
                    && matches!(res_t, HalfTaint::UniformPredMask(eid) if eid != 0 && eid == cur_eid)
                {
                    local_scc64.insert(inst.offset);
                    state.scc = if prev_exec_nz {
                        SccTaint::Uniform
                    } else {
                        SccTaint::UniformPredNz(cur_eid)
                    };
                } else if dst_c == 126 {
                    local_scc64.insert(inst.offset);
                    state.scc = SccTaint::MaskExecNz;
                } else if dst_c < 125 && res_t.is_exact_mask() {
                    state.scc = SccTaint::MaskPairNz {
                        reg: dst_c as u8,
                        inst_off: inst.offset,
                    };
                } else {
                    state.scc = SccTaint::Divergent;
                }
            } else if dst_c < 127 {
                Self::invalidate_scc_pair_if_written(state, dst_c);
                Self::invalidate_scc_pair_if_written(state, dst_c + 1);
            }
            return true;
        }

        if name == "s_mov_b32"
            && let Fields::Sop { dst, src, .. } = &fields
        {
            let dst_c = match *dst {
                Some(Operand::Scalar { code, .. }) => usize::from(code & 0x7F),
                _ => 128,
            };
            if dst_c >= 126 {
                return false;
            }
            let (t, par, zd, vid, is_b01) = if matches!(src.first(), Some(Operand::Const(253)))
                && matches!(state.scc, SccTaint::UniformPredNz(_) | SccTaint::MaskExecNz)
            {
                let eid = match state.scc {
                    SccTaint::UniformPredNz(e) => e,
                    SccTaint::MaskExecNz => state.exec_mask_id,
                    _ => 0,
                };
                if eid != 0 {
                    (
                        HalfTaint::UniformPredBool(eid),
                        (dst_c & 1) as u8,
                        state.z_depth[126].min(state.z_depth[127]),
                        tracker.fresh(),
                        false,
                    )
                } else {
                    (HalfTaint::Divergent, (dst_c & 1) as u8, 0, 0, false)
                }
            } else if matches!(src.first(), Some(Operand::Const(253)))
                && state.scc == SccTaint::Uniform
            {
                let vid = if state.scc_bool_vid != 0 {
                    state.scc_bool_vid
                } else {
                    tracker.fresh()
                };
                (HalfTaint::Uniform, (dst_c & 1) as u8, 0, vid, true)
            } else if const_tainted {
                (HalfTaint::Divergent, (dst_c & 1) as u8, 0, 0, false)
            } else {
                match src.first() {
                    Some(Operand::Scalar { code, .. }) => {
                        let sc = usize::from(code & 0x7F);
                        if sc >= 128 {
                            (HalfTaint::Uniform, (dst_c & 1) as u8, 0, tracker.fresh(), false)
                        } else {
                            let st = state.sgpr[sc];
                            if state.val_id[sc] == 0
                                && (st.is_exact_mask()
                                    || matches!(st, HalfTaint::UniformPredBool(_)))
                            {
                                state.val_id[sc] = tracker.fresh();
                            }
                            match st {
                                HalfTaint::Uniform => (
                                    HalfTaint::Uniform,
                                    (dst_c & 1) as u8,
                                    state.z_depth[sc],
                                    state.val_id[sc],
                                    state.bool01[sc],
                                ),
                                HalfTaint::UniformPredBool(e) => (
                                    HalfTaint::UniformPredBool(e),
                                    (dst_c & 1) as u8,
                                    state.z_depth[sc],
                                    state.val_id[sc],
                                    false,
                                ),
                                HalfTaint::Mask | HalfTaint::UniformPredMask(_) => (
                                    st,
                                    state.parity[sc],
                                    state.z_depth[sc],
                                    state.val_id[sc],
                                    false,
                                ),
                                HalfTaint::MaskIfExec(e) if e != 0 => (
                                    st,
                                    state.parity[sc],
                                    state.z_depth[sc],
                                    state.val_id[sc],
                                    false,
                                ),
                                HalfTaint::Waterfall if allow_waterfall => (
                                    HalfTaint::Waterfall,
                                    (dst_c & 1) as u8,
                                    0,
                                    state.val_id[sc],
                                    false,
                                ),
                                _ => (
                                    HalfTaint::Divergent,
                                    (dst_c & 1) as u8,
                                    0,
                                    state.val_id[sc],
                                    false,
                                ),
                            }
                        }
                    }
                    Some(Operand::Const(128) | Operand::Literal(0)) => (
                        HalfTaint::Uniform,
                        (dst_c & 1) as u8,
                        u32::MAX,
                        tracker.fresh(),
                        true,
                    ),
                    Some(Operand::Const(129) | Operand::Literal(1)) => (
                        HalfTaint::Uniform,
                        (dst_c & 1) as u8,
                        0,
                        tracker.fresh(),
                        true,
                    ),
                    _ => (HalfTaint::Uniform, (dst_c & 1) as u8, 0, tracker.fresh(), false),
                }
            };
            let cv = if const_tainted {
                None
            } else {
                match src.first() {
                    Some(Operand::Scalar { code, .. }) => {
                        let sc = usize::from(code & 0x7F);
                        if sc < 128 { state.const_val[sc] } else { None }
                    }
                    Some(Operand::Literal(v)) => Some(*v),
                    Some(Operand::Const(k @ 128..=192)) => Some(u32::from(*k - 128)),
                    Some(Operand::Const(k @ 193..=208)) => Some((-(i32::from(*k) - 192)) as u32),
                    _ => None,
                }
            };
            state.sgpr[dst_c] = t;
            state.parity[dst_c] = par;
            state.z_depth[dst_c] = zd;
            state.val_id[dst_c] = vid;
            state.uniform_bool_mask[dst_c] = false;
            state.known_nz[dst_c] = false;
            state.const_val[dst_c] = cv;
            state.bool01[dst_c] = is_b01;
            Self::invalidate_scc_pair_if_written(state, dst_c);
            writes.sgpr[dst_c] = true;
            return true;
        }

        if matches!(name, "s_cmp_lg_i32" | "s_cmp_lg_u32")
            && !const_tainted
            && let Fields::Sop { src, .. } = &fields
            && src.len() >= 2
        {
            let is_zero = |o: &Operand| matches!(*o, Operand::Const(128) | Operand::Literal(0));
            let reg_of = |o: &Operand| match *o {
                Operand::Scalar { code, .. } => {
                    let c = usize::from(code & 0x7F);
                    (c < 128).then_some(c)
                }
                _ => None,
            };
            let target_reg = if is_zero(&src[1]) {
                reg_of(&src[0])
            } else if is_zero(&src[0]) {
                reg_of(&src[1])
            } else {
                None
            };
            if let Some(c) = target_reg {
                if let HalfTaint::UniformPredBool(e) = state.sgpr[c]
                    && e != 0
                    && tracker.exec_is_subset_of(state.exec_mask_id, e)
                {
                    state.scc = if state.exec_known_nz && e == state.exec_mask_id {
                        SccTaint::Uniform
                    } else {
                        SccTaint::UniformPredNz(e)
                    };
                    state.scc_bool_vid = 0;
                    writes.scc = true;
                    return true;
                }
                if state.sgpr[c] == HalfTaint::Uniform && state.bool01[c] {
                    if state.val_id[c] == 0 {
                        state.val_id[c] = tracker.fresh();
                    }
                    state.scc = SccTaint::Uniform;
                    state.scc_bool_vid = state.val_id[c];
                    writes.scc = true;
                    return true;
                }
            }
        }

        // General instruction: pure SALU propagates `Divergent` into `dst < 126`/`SCC`;
        // all memory/VALU/export/DS instructions reject any `Mask` or `Divergent` explicit SGPR.
        let mut exp_r = [false; 128];
        let mut exp_w = [false; 128];
        collect_sgpr_rw(&fields, name, &mut exp_r, &mut exp_w);
        if matches!(
            name,
            "s_cmov_b32" | "s_bitset0_b32" | "s_bitset1_b32" | "s_bitset0_b64" | "s_bitset1_b64"
        ) {
            for c in 0..128 {
                if exp_w[c] {
                    exp_r[c] = true;
                }
            }
        }
        if exp_w[126] || exp_w[127] {
            return false;
        }
        let (scc_waterfall, scc_bad) = if inst_reads_scc(&fields, name) {
            match state.scc {
                SccTaint::Uniform => (false, false),
                SccTaint::Waterfall if allow_waterfall => (true, false),
                _ => (false, true),
            }
        } else {
            (false, false)
        };
        if scc_bad && !is_pure_salu {
            return false;
        }
        let mut any_waterfall = scc_waterfall || const_waterfall;
        let mut any_divergent = const_tainted || scc_bad;
        for c in 0..128 {
            if exp_r[c] {
                match state.sgpr[c] {
                    HalfTaint::Uniform => {}
                    HalfTaint::Waterfall if allow_waterfall => any_waterfall = true,
                    _ if is_pure_salu => any_divergent = true,
                    _ => return false,
                }
            }
        }
        let out_taint = if any_divergent {
            HalfTaint::Divergent
        } else if any_waterfall {
            HalfTaint::Waterfall
        } else {
            HalfTaint::Uniform
        };
        let movk_const = if name == "s_movk_i32"
            && !any_divergent
            && !any_waterfall
            && let Fields::Sop { imm: Some(imm), .. } = &fields
        {
            Some(i32::from(*imm as i16) as u32)
        } else {
            None
        };
        for c in 0..126 {
            if exp_w[c] {
                state.sgpr[c] = out_taint;
                state.parity[c] = (c & 1) as u8;
                state.z_depth[c] = 0;
                state.val_id[c] = if any_divergent { 0 } else { tracker.fresh() };
                state.uniform_bool_mask[c] = false;
                state.known_nz[c] = false;
                state.const_val[c] = movk_const;
                state.bool01[c] = matches!(movk_const, Some(0 | 1));
                writes.sgpr[c] = true;
            }
        }
        if inst_writes_scc(name) {
            state.scc = if any_divergent {
                SccTaint::Divergent
            } else if any_waterfall {
                SccTaint::Waterfall
            } else {
                SccTaint::Uniform
            };
            state.scc_bool_vid = 0;
            writes.scc = true;
        } else {
            for (c, &written) in exp_w.iter().enumerate().take(126) {
                if written {
                    Self::invalidate_scc_pair_if_written(state, c);
                }
            }
        }
        Self::update_vgpr_uniformity(inst, name, &fields, state, tracker, writes);
        true
    }

    fn try_waterfall_loop(
        &self,
        body: &Region,
        state: &mut HalfState,
        tracker: &mut HalfTracker,
        writes: &mut WriteLog,
        meta: &mut LocalHalfMeta,
        guard_depth: u32,
    ) -> bool {
        use crate::gfx10::{Fields, Operand};
        let Some((blk_idx, cond_op, cont_when_true)) = extract_single_block_loop(body) else {
            return false;
        };
        if !state.sgpr[126].is_exact_mask() || !state.sgpr[127].is_exact_mask() {
            return false;
        }
        let exec_z = state.z_depth[126].min(state.z_depth[127]);
        if guard_depth > 0 && exec_z < guard_depth {
            return false;
        }
        let guarded = !state.exec_known_nz;
        let repeats_on_scc1 = (cond_op == "s_cbranch_scc1" && cont_when_true)
            || (cond_op == "s_cbranch_scc0" && !cont_when_true);
        if !repeats_on_scc1 {
            return false;
        }
        let insts = &self.cfg.blocks[blk_idx].insts;
        let mut term_idx = None;
        for (idx, inst) in insts.iter().enumerate().rev() {
            let name = inst.name().unwrap_or("");
            if name == "s_nop" || name.starts_with("s_waitcnt") {
                continue;
            }
            if name == "s_andn2_wrexec_b64" {
                term_idx = Some(idx);
            }
            break;
        }
        let Some(term_idx) = term_idx else {
            return false;
        };
        let Fields::Sop {
            dst: Some(Operand::Scalar { code: rem_dst, .. }),
            src: rem_src,
            ..
        } = insts[term_idx].fields(true)
        else {
            return false;
        };
        let Some(Operand::Scalar { code: rem_src_c, .. }) = rem_src.first().copied() else {
            return false;
        };
        let rem_c = usize::from(rem_dst & 0x7F);
        if rem_c != usize::from(rem_src_c & 0x7F) || rem_c >= 125 {
            return false;
        }
        if !state.sgpr[rem_c].is_exact_mask() || !state.sgpr[rem_c + 1].is_exact_mask() {
            return false;
        }
        let rem_z = state.z_depth[rem_c].min(state.z_depth[rem_c + 1]);
        if guard_depth > 0 && rem_z < guard_depth {
            return false;
        }
        let rem_eq_exec = state.val_id[rem_c] != 0
            && state.val_id[rem_c] == state.val_id[126]
            && state.val_id[rem_c + 1] != 0
            && state.val_id[rem_c + 1] == state.val_id[127];
        // A guarded waterfall wraps the loop in `if (my_word(EXEC) != 0)`. If `s_rem` is not
        // provably equal to `EXEC`, a half-warp with `EXEC == 0` and `s_rem != 0` would wrongly
        // skip iterations 2+ that execute its remaining `s_rem` lanes in genuine Wave64.
        if guarded && !rem_eq_exec {
            return false;
        }

        // Fixpoint over iterations 1 and 2+: any SGPR/VGPR/lane written inside the loop becomes
        // loop-carried `Divergent`/non-uniform on subsequent iterations and must not be read as
        // `Uniform` or stale `Waterfall` before being overwritten.
        let mut poison_sgpr = [false; 128];
        let mut poison_vgpr = [false; 256];
        let mut poison_lanes: HashSet<(u8, u8)> = HashSet::new();
        let mut all_writes = WriteLog::default();
        let mut all_scc = HashSet::new();
        let mut converged = false;
        for pass in 0..8usize {
            let mut wf_state = state.clone();
            wf_state.exec_known_nz = true;
            if pass > 0 {
                let iter_z = exec_z.min(rem_z);
                wf_state.z_depth[126] = iter_z;
                wf_state.z_depth[127] = iter_z;
                wf_state.uniform_bool_mask[126] = false;
                wf_state.uniform_bool_mask[127] = false;
                wf_state.const_val[126] = None;
                wf_state.const_val[127] = None;
                tracker.set_exec_mask_id(&mut wf_state, 0, 0);
                wf_state.scc = state.scc.join(SccTaint::Uniform);
                for c in 0..126 {
                    if poison_sgpr[c] {
                        wf_state.sgpr[c] = HalfTaint::Divergent;
                        wf_state.z_depth[c] = 0;
                        wf_state.val_id[c] = 0;
                        wf_state.uniform_bool_mask[c] = false;
                        wf_state.known_nz[c] = false;
                        wf_state.const_val[c] = None;
                        Self::invalidate_scc_pair_if_written(&mut wf_state, c);
                    }
                }
                for &key in &poison_lanes {
                    wf_state.lanes.insert(key, (HalfTaint::Divergent, 0, 0, 0));
                }
                for r in 0..256 {
                    if poison_vgpr[r] {
                        wf_state.vgpr_u_exec[r] = 0;
                    }
                }
            }
            let mut wf_writes = WriteLog::default();
            let mut wf_scc = HashSet::new();
            let mut i = 0usize;
            let mut captured_any = false;
            while i < term_idx {
                let inst = &insts[i];
                let name = inst.name().unwrap_or("");
                if name == "v_readfirstlane_b32" && !self.uniform_rfl.contains(&inst.offset) {
                    let Fields::Valu(v) = inst.fields(true) else {
                        return false;
                    };
                    let (Some(Operand::Scalar { code: sk, .. }), Some(Operand::Vector { reg: vk, .. })) =
                        (v.dst, v.src.first().copied())
                    else {
                        return false;
                    };
                    let sk_c = usize::from(sk);
                    if sk_c >= 126 || sk_c == rem_c || sk_c == rem_c + 1 {
                        return false;
                    }
                    let mut j = i + 1;
                    while j < term_idx {
                        let n2 = insts[j].name().unwrap_or("");
                        if n2 == "s_nop" || n2.starts_with("s_waitcnt") {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    if j >= term_idx {
                        return false;
                    }
                    let cmp_name = insts[j].name().unwrap_or("");
                    if !matches!(cmp_name, "v_cmpx_eq_i32" | "v_cmpx_eq_u32") {
                        return false;
                    }
                    let Fields::Valu(cv) = insts[j].fields(true) else {
                        return false;
                    };
                    if cv.dpp.is_some()
                        || cv.sdwa.is_some()
                        || cv.abs != 0
                        || cv.neg != 0
                        || cv.src.len() < 2
                    {
                        return false;
                    }
                    let eq_pair = match (cv.src[0], cv.src[1]) {
                        (Operand::Scalar { code: sc, .. }, Operand::Vector { reg: vr, .. })
                        | (Operand::Vector { reg: vr, .. }, Operand::Scalar { code: sc, .. }) => {
                            usize::from(sc & 0x7F) == sk_c && vr == vk
                        }
                        _ => false,
                    };
                    if !eq_pair {
                        return false;
                    }
                    wf_state.sgpr[sk_c] = HalfTaint::Waterfall;
                    wf_state.z_depth[sk_c] = 0;
                    wf_state.val_id[sk_c] = tracker.fresh();
                    wf_state.uniform_bool_mask[sk_c] = false;
                    wf_state.known_nz[sk_c] = false;
                    wf_state.const_val[sk_c] = None;
                    Self::invalidate_scc_pair_if_written(&mut wf_state, sk_c);
                    wf_writes.sgpr[sk_c] = true;
                    wf_state.sgpr[126] = HalfTaint::Mask;
                    wf_state.sgpr[127] = HalfTaint::Mask;
                    wf_state.uniform_bool_mask[126] = false;
                    wf_state.uniform_bool_mask[127] = false;
                    wf_state.const_val[126] = None;
                    wf_state.const_val[127] = None;
                    tracker.narrow_exec(&mut wf_state);
                    wf_writes.sgpr[126] = true;
                    wf_writes.sgpr[127] = true;
                    captured_any = true;
                    i = j + 1;
                    continue;
                }
                if !self.step_inst(
                    inst,
                    &mut wf_state,
                    tracker,
                    &mut wf_writes,
                    &mut wf_scc,
                    guard_depth,
                    captured_any,
                    true,
                ) {
                    return false;
                }
                if wf_writes.sgpr[rem_c] || wf_writes.sgpr[rem_c + 1] {
                    return false;
                }
                i += 1;
            }
            if !captured_any {
                return false;
            }
            all_writes.merge_from(&wf_writes);
            all_scc.extend(wf_scc);

            let mut grew = false;
            for c in 0..126 {
                if c != rem_c && c != rem_c + 1 && wf_writes.sgpr[c] && !poison_sgpr[c] {
                    poison_sgpr[c] = true;
                    grew = true;
                }
            }
            for r in 0..256 {
                if wf_writes.vgpr[r] && !poison_vgpr[r] {
                    poison_vgpr[r] = true;
                    grew = true;
                }
            }
            for &key in &wf_writes.lanes {
                if poison_lanes.insert(key) {
                    grew = true;
                }
            }
            if !grew && pass > 0 {
                converged = true;
                break;
            }
        }
        if !converged {
            return false;
        }
        let wf_writes = all_writes;
        let mut wf_scc = all_scc;

        wf_scc.insert(insts[term_idx].offset);
        meta.scc64.extend(wf_scc);
        if guarded {
            meta.guarded_waterfalls.insert(blk_idx);
        }
        for c in 0..126 {
            if wf_writes.sgpr[c] {
                state.sgpr[c] = HalfTaint::Divergent;
                state.z_depth[c] = 0;
                state.val_id[c] = 0;
                state.uniform_bool_mask[c] = false;
                state.known_nz[c] = false;
                state.const_val[c] = None;
                writes.sgpr[c] = true;
            }
        }
        for &key in &wf_writes.lanes {
            state.lanes.insert(key, (HalfTaint::Divergent, 0, 0, 0));
            writes.lanes.insert(key);
        }
        tracker.set_exec_mask_id(state, 0, 0);
        let (e0, e1) = (state.val_id[126], state.val_id[127]);
        let out_z = if guarded { exec_z.min(rem_z) } else { rem_z };
        if !guarded || rem_eq_exec {
            state.sgpr[rem_c] = HalfTaint::Mask;
            state.sgpr[rem_c + 1] = HalfTaint::Mask;
            state.z_depth[rem_c] = out_z;
            state.z_depth[rem_c + 1] = out_z;
            state.val_id[rem_c] = e0;
            state.val_id[rem_c + 1] = e1;
        } else {
            state.sgpr[rem_c] = HalfTaint::Divergent;
            state.sgpr[rem_c + 1] = HalfTaint::Divergent;
            state.z_depth[rem_c] = 0;
            state.z_depth[rem_c + 1] = 0;
            state.val_id[rem_c] = 0;
            state.val_id[rem_c + 1] = 0;
        }
        state.uniform_bool_mask[rem_c] = false;
        state.uniform_bool_mask[rem_c + 1] = false;
        state.known_nz[rem_c] = false;
        state.known_nz[rem_c + 1] = false;
        state.const_val[rem_c] = None;
        state.const_val[rem_c + 1] = None;
        writes.sgpr[rem_c] = true;
        writes.sgpr[rem_c + 1] = true;
        state.sgpr[126] = HalfTaint::Mask;
        state.sgpr[127] = HalfTaint::Mask;
        state.z_depth[126] = out_z;
        state.z_depth[127] = out_z;
        state.uniform_bool_mask[126] = false;
        state.uniform_bool_mask[127] = false;
        state.known_nz[126] = false;
        state.known_nz[127] = false;
        state.const_val[126] = None;
        state.const_val[127] = None;
        writes.sgpr[126] = true;
        writes.sgpr[127] = true;
        state.scc = if guarded {
            SccTaint::Divergent
        } else {
            SccTaint::MaskExecNz
        };
        writes.scc = true;
        state.exec_known_nz = false;
        for r in 0..256 {
            if wf_writes.vgpr[r] {
                state.vgpr_u_exec[r] = 0;
                writes.vgpr[r] = true;
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn try_xor_swap(
        &self,
        insts: &[crate::gfx10::Instruction],
        idx: usize,
        state: &mut HalfState,
        tracker: &mut HalfTracker,
        writes: &mut WriteLog,
        local_scc64: &mut HashSet<usize>,
        guard_depth: u32,
    ) -> Option<usize> {
        use crate::gfx10::{Fields, Operand};
        if idx + 2 >= insts.len() {
            return None;
        }
        let parse_xor = |inst: &crate::gfx10::Instruction| -> Option<(usize, usize, usize, usize)> {
            let width = match inst.name() {
                Some("s_xor_b32") => 1usize,
                Some("s_xor_b64") => 2usize,
                _ => return None,
            };
            if let Fields::Sop {
                dst: Some(Operand::Scalar { code: d, .. }),
                src,
                ..
            } = inst.fields(true)
                && let [
                    Operand::Scalar { code: s0, .. },
                    Operand::Scalar { code: s1, .. },
                ] = src.as_slice()
            {
                let (dc, c0, c1) = (
                    usize::from(d & 0x7F),
                    usize::from(s0 & 0x7F),
                    usize::from(s1 & 0x7F),
                );
                let max_base = 108 - (width - 1);
                let disjoint = c0.abs_diff(c1) >= width;
                if dc < max_base && c0 < max_base && c1 < max_base && disjoint && (dc == c0 || dc == c1) {
                    return Some((dc, c0, c1, width));
                }
            }
            None
        };
        let (d0, a, b, width) = parse_xor(&insts[idx])?;
        let same_pair = |u: usize, v: usize, w: usize| {
            w == width && ((u == a && v == b) || (u == b && v == a))
        };
        let touches_pair_or_scc = |inst: &crate::gfx10::Instruction| -> bool {
            let Some(name) = inst.name() else { return true };
            let fields = inst.fields(true);
            if inst_reads_scc(&fields, name) {
                return true;
            }
            if let Some(bd) = non_exec_ballot_dst(&fields, name) {
                let bd = usize::from(bd);
                for off in 0..width {
                    if a + off == bd || a + off == bd + 1 || b + off == bd || b + off == bd + 1 {
                        return true;
                    }
                }
            }
            if (0..width).any(|off| {
                a + off == 106 || a + off == 107 || b + off == 106 || b + off == 107
            }) {
                let reads_vccz = match &fields {
                    Fields::Sop { src, .. } => src.iter().any(|o| matches!(o, Operand::Const(251))),
                    Fields::Valu(v) => v.src.iter().any(|o| matches!(o, Operand::Const(251))),
                    _ => false,
                };
                if reads_vccz {
                    return true;
                }
            }
            let mut r = [false; 128];
            let mut w = [false; 128];
            collect_sgpr_rw(&fields, name, &mut r, &mut w);
            (0..width).any(|off| r[a + off] || w[a + off] || r[b + off] || w[b + off])
        };
        let max_k1 = (idx + 16).min(insts.len());
        let mut k1 = None;
        for (j, inst) in insts.iter().enumerate().take(max_k1).skip(idx + 1) {
            if let Some((d1, a1, b1, w1)) = parse_xor(inst)
                && same_pair(a1, b1, w1)
                && d1 != d0
            {
                k1 = Some((j, d1));
                break;
            }
            if touches_pair_or_scc(inst) {
                return None;
            }
        }
        let (k1, d1) = k1?;
        let max_k2 = (k1 + 16).min(insts.len());
        let mut k2 = None;
        for (j, inst) in insts.iter().enumerate().take(max_k2).skip(k1 + 1) {
            if let Some((d2, a2, b2, w2)) = parse_xor(inst)
                && same_pair(a2, b2, w2)
                && d2 == d0
            {
                k2 = Some(j);
                break;
            }
            if touches_pair_or_scc(inst) {
                return None;
            }
        }
        let k2 = k2?;
        let mut tmp_state = state.clone();
        let mut tmp_writes = WriteLog::default();
        let mut tmp_scc = HashSet::new();
        for (j, inst) in insts.iter().enumerate().take(k2).skip(idx + 1) {
            if j == k1 {
                continue;
            }
            if !self.step_inst(
                inst,
                &mut tmp_state,
                tracker,
                &mut tmp_writes,
                &mut tmp_scc,
                guard_depth,
                false,
                false,
            ) {
                return None;
            }
        }
        *state = tmp_state;
        writes.merge_from(&tmp_writes);
        local_scc64.extend(tmp_scc);

        let mut all_uniform = true;
        for off in 0..width {
            let (x, y) = (d0 + off, d1 + off);
            state.sgpr.swap(x, y);
            state.parity.swap(x, y);
            state.z_depth.swap(x, y);
            state.val_id.swap(x, y);
            state.const_val.swap(x, y);
            state.bool01.swap(x, y);
            if width == 2 && off == 0 {
                state.uniform_bool_mask.swap(x, y);
                state.known_nz.swap(x, y);
            } else if width == 1 {
                state.uniform_bool_mask[x] = false;
                state.uniform_bool_mask[y] = false;
                state.known_nz[x] = false;
                state.known_nz[y] = false;
            } else {
                state.uniform_bool_mask.swap(x, y);
                state.known_nz.swap(x, y);
            }
            for r in [x, y] {
                if !matches!(
                    state.sgpr[r],
                    HalfTaint::Mask | HalfTaint::UniformPredMask(_) | HalfTaint::MaskIfExec(_)
                ) {
                    state.parity[r] = (r & 1) as u8;
                }
            }
            writes.sgpr[x] = true;
            writes.sgpr[y] = true;
            if state.sgpr[x] != HalfTaint::Uniform || state.sgpr[y] != HalfTaint::Uniform {
                all_uniform = false;
            }
        }
        writes.scc = true;
        state.scc_bool_vid = 0;
        state.scc = if all_uniform {
            SccTaint::Uniform
        } else {
            SccTaint::Divergent
        };
        Some(k2 + 1)
    }

    #[allow(clippy::too_many_arguments)]
    fn step_block_insts(
        &self,
        b: usize,
        state: &mut HalfState,
        tracker: &mut HalfTracker,
        writes: &mut WriteLog,
        local_scc64: &mut HashSet<usize>,
        guard_depth: u32,
    ) -> bool {
        let insts = &self.cfg.blocks[b].insts;
        let mut idx = 0usize;
        while idx < insts.len() {
            if let Some(next_idx) =
                self.try_xor_swap(insts, idx, state, tracker, writes, local_scc64, guard_depth)
            {
                idx = next_idx;
                continue;
            }
            let inst = &insts[idx];
            if !self.step_inst(
                inst,
                state,
                tracker,
                writes,
                local_scc64,
                guard_depth,
                false,
                false,
            ) {
                return false;
            }
            idx += 1;
        }
        true
    }

    /// Recognizes a read-only half-warp-local `AllEqual` diamond (`v_readfirstlane_b32 s_pick,
    /// v_key; v_cmp_ne_{i32,u32} vcc, s_pick, v_key; s_cbranch_vcc{nz,z}`) where both arms perform
    /// strictly read-only work (no barriers, stores, atomics, LDS writes, or exports), only use
    #[allow(clippy::too_many_arguments)]
    fn try_step_all_equal_if(
        &self,
        header: usize,
        cond_op: &str,
        then_body: &Region,
        else_body: &Region,
        state: &mut HalfState,
        tracker: &mut HalfTracker,
        writes: &mut WriteLog,
        meta: &mut LocalHalfMeta,
        guard_depth: u32,
    ) -> bool {
        use crate::gfx10::{Encoding as E, Fields, Operand};
        if !matches!(cond_op, "s_cbranch_vccnz" | "s_cbranch_vccz") {
            return false;
        }
        if !region_has_no_exits(then_body, 0) || !region_has_no_exits(else_body, 0) {
            return false;
        }
        let insts = &self.cfg.blocks[header].insts;
        let is_ignorable = |n: &str| {
            matches!(
                n,
                "s_waitcnt"
                    | "s_waitcnt_vscnt"
                    | "s_waitcnt_depctr"
                    | "s_nop"
                    | "v_nop"
                    | "s_clause"
            )
        };
        let Some(cmp_idx) = insts
            .iter()
            .rposition(|i| !is_ignorable(i.name().unwrap_or("")))
        else {
            return false;
        };
        let cmp_name = insts[cmp_idx].name().unwrap_or("");
        if !matches!(cmp_name, "v_cmp_ne_i32" | "v_cmp_ne_u32") {
            return false;
        }
        let Fields::Valu(cv) = insts[cmp_idx].fields(true) else {
            return false;
        };
        if cv.dpp.is_some()
            || cv.sdwa.is_some()
            || cv.abs != 0
            || cv.neg != 0
            || cv.src.len() < 2
            || !matches!(cv.dst, Some(Operand::Scalar { code: 106, .. }))
        {
            return false;
        }
        let Some(rfl_idx) = insts[..cmp_idx]
            .iter()
            .rposition(|i| !is_ignorable(i.name().unwrap_or("")))
        else {
            return false;
        };
        if insts[rfl_idx].name() != Some("v_readfirstlane_b32") {
            return false;
        }
        let Fields::Valu(rv) = insts[rfl_idx].fields(true) else {
            return false;
        };
        let (
            Some(Operand::Scalar {
                code: s_pick_raw, ..
            }),
            Some(Operand::Vector { reg: v_key, .. }),
        ) = (rv.dst, rv.src.first().copied())
        else {
            return false;
        };
        let s_pick = usize::from(s_pick_raw);
        if s_pick >= 126 {
            return false;
        }
        let cmp_matches = match (cv.src[0], cv.src[1]) {
            (Operand::Scalar { code: sc, .. }, Operand::Vector { reg: vr, .. })
            | (Operand::Vector { reg: vr, .. }, Operand::Scalar { code: sc, .. }) => {
                usize::from(sc & 0x7F) == s_pick && vr == v_key
            }
            _ => false,
        };
        if !cmp_matches {
            return false;
        }

        let mut pre_st = state.clone();
        let mut pre_w = WriteLog::default();
        let mut pre_scc = HashSet::new();
        let mut idx = 0usize;
        while idx < rfl_idx {
            if let Some(next_idx) = self.try_xor_swap(
                &insts[..rfl_idx],
                idx,
                &mut pre_st,
                tracker,
                &mut pre_w,
                &mut pre_scc,
                guard_depth,
            ) {
                idx = next_idx;
                continue;
            }
            let mut iw = WriteLog::default();
            if !self.step_inst(
                &insts[idx],
                &mut pre_st,
                tracker,
                &mut iw,
                &mut pre_scc,
                guard_depth,
                false,
                false,
            ) {
                return false;
            }
            pre_w.merge_from(&iw);
            idx += 1;
        }
        if !pre_st.sgpr[126].is_exact_mask() || !pre_st.sgpr[127].is_exact_mask() {
            return false;
        }
        let req_depth = guard_depth.max(pre_st.exit_exec_depth);
        if req_depth > 0 && pre_st.z_depth[126].min(pre_st.z_depth[127]) < req_depth {
            return false;
        }
        pre_st.ensure_val_ids(tracker);
        let (e0, e1) = (pre_st.val_id[126], pre_st.val_id[127]);
        let mut saved_exec_pairs: Vec<usize> = (0..=124usize)
            .step_by(2)
            .filter(|&p| {
                p != s_pick
                    && p + 1 != s_pick
                    && pre_st.val_id[p] == e0
                    && pre_st.val_id[p + 1] == e1
                    && pre_st.parity[p] == (p & 1) as u8
                    && pre_st.parity[p + 1] == ((p + 1) & 1) as u8
            })
            .collect();

        let (all_eq_arm, mixed_arm) = if cond_op == "s_cbranch_vccnz" {
            (else_body, then_body)
        } else {
            (then_body, else_body)
        };

        let mut arm_w = WriteLog::default();
        let mut arm_scc64 = HashSet::new();
        let mut arm_vcc_br = HashSet::new();

        let check_block = |b: usize,
                           is_all_equal: bool,
                           arm_w: &mut WriteLog,
                           arm_scc64: &mut HashSet<usize>|
         -> Option<Option<(usize, u32, u8)>> {
            let b_insts = &self.cfg.blocks[b].insts;
            let reds = super::reduce::plan(b_insts, true);
            let mut red_capture: HashMap<usize, (u32, u8)> = HashMap::new();
            for (&k, &act) in &reds {
                if let super::reduce::Act::Capture { slot, op, .. } = act {
                    if let Fields::Valu(v) = b_insts[k].fields(true)
                        && let Some(Operand::Vector { reg: v_src, .. }) = v.src.get(1)
                    {
                        red_capture.insert(slot, (op.identity(), *v_src));
                    } else {
                        return None;
                    }
                }
            }
            let mut local_u_vgpr = [false; 256];
            let mut pending_red: Option<(usize, u32, u8, bool)> = None; // (s_res, ident, v_src, cmp_seen)
            for (k, inst) in b_insts.iter().enumerate() {
                let name = inst.name()?;
                if name == "s_barrier"
                    || name.starts_with("s_sendmsg")
                    || name.starts_with("s_movrel")
                    || name.starts_with("s_wqm")
                    || name.starts_with("s_call")
                    || name.starts_with("s_setpc")
                    || name.starts_with("s_swappc")
                    || matches!(inst.encoding, E::Exp)
                    || writes_any_memory(inst, name)
                    || name.starts_with("ds_bpermute")
                    || name.starts_with("ds_permute")
                    || name.starts_with("ds_swizzle")
                    || (self.plan.needs_lds_sync && classify_lds_op(inst, true) != LdsOp::None)
                    || matches!(
                        name,
                        "s_bcnt1_i32_b64"
                            | "s_ff1_i32_b64"
                            | "s_flbit_i32_b64"
                            | "s_bitcmp0_b64"
                            | "s_bitcmp1_b64"
                    )
                {
                    return None;
                }
                let fields = inst.fields(true);
                let has_execz = match &fields {
                    Fields::Sop { src, .. } => src.contains(&Operand::Const(252)),
                    Fields::Valu(v) => v.src.contains(&Operand::Const(252)),
                    _ => false,
                };
                if has_execz {
                    return None;
                }

                let mut sr = [false; 128];
                let mut sw = [false; 128];
                collect_sgpr_rw(&fields, name, &mut sr, &mut sw);
                for c in 0..128 {
                    if sw[c] {
                        arm_w.sgpr[c] = true;
                    }
                }
                if inst_writes_scc(name) {
                    arm_w.scc = true;
                    if name.ends_with("_b64") {
                        arm_scc64.insert(inst.offset);
                    }
                }
                fn mark_vgpr_w(
                    op: &Operand,
                    is_u: bool,
                    arm_w: &mut WriteLog,
                    local_u_vgpr: &mut [bool; 256],
                ) {
                    if let Operand::Vector { reg, dwords } = *op {
                        for d in 0..dwords.max(1) {
                            let r = usize::from(reg) + usize::from(d);
                            if r < 256 {
                                arm_w.vgpr[r] = true;
                                local_u_vgpr[r] = is_u;
                            }
                        }
                    }
                }
                if let Some(&act) = reds.get(&k) {
                    match act {
                        super::reduce::Act::Capture { reg, .. } => {
                            arm_w.vgpr[usize::from(reg)] = true;
                            local_u_vgpr[usize::from(reg)] = false;
                        }
                        super::reduce::Act::Settle { reg, tmp, .. } => {
                            arm_w.vgpr[usize::from(reg)] = true;
                            arm_w.vgpr[usize::from(tmp)] = true;
                            local_u_vgpr[usize::from(reg)] = false;
                            local_u_vgpr[usize::from(tmp)] = false;
                        }
                        super::reduce::Act::Fold { .. } => {}
                        super::reduce::Act::Read { slot, high } => {
                            let Fields::Valu(v) = &fields else {
                                return None;
                            };
                            let Some(Operand::Scalar { code, .. }) = v.dst else {
                                return None;
                            };
                            let sc = usize::from(code);
                            if high {
                                let &(ident, v_src) = red_capture.get(&slot)?;
                                if sc >= 128 || pending_red.is_some() {
                                    return None;
                                }
                                pending_red = Some((sc, ident, v_src, false));
                            }
                        }
                    }
                    continue;
                }

                if let Some((s_res, ident, v_src, ref mut cmp_seen)) = pending_red {
                    if !*cmp_seen
                        && matches!(name, "s_cmp_eq_i32" | "s_cmp_eq_u32")
                        && let Fields::Sop { src, .. } = &fields
                        && src.len() >= 2
                    {
                        let lit_eq = |o: &Operand| match *o {
                            Operand::Const(c @ 128..=192) => u32::from(c - 128) == ident,
                            Operand::Const(c @ 193..=208) => {
                                0u32.wrapping_sub(u32::from(c - 192)) == ident
                            }
                            Operand::Literal(x) => x == ident,
                            _ => false,
                        };
                        let reg_eq = |o: &Operand| matches!(*o, Operand::Scalar { code, .. } if usize::from(code & 0x7F) == s_res);
                        if (reg_eq(&src[0]) && lit_eq(&src[1]))
                            || (reg_eq(&src[1]) && lit_eq(&src[0]))
                        {
                            *cmp_seen = true;
                            continue;
                        }
                    }
                    if sr[s_res] || sw[s_res] || *cmp_seen && !is_ignorable(name) {
                        return None;
                    }
                    let _ = v_src;
                }

                if name == "v_readfirstlane_b32" {
                    let Fields::Valu(v) = &fields else {
                        return None;
                    };
                    let Some(Operand::Vector { reg, .. }) = v.src.first() else {
                        return None;
                    };
                    if !self.uniform_rfl.contains(&inst.offset)
                        && !(is_all_equal && local_u_vgpr[usize::from(*reg)])
                    {
                        return None;
                    }
                    continue;
                }
                if matches!(name, "v_readlane_b32" | "v_writelane_b32") {
                    let Fields::Valu(v) = &fields else {
                        return None;
                    };
                    let vreg = if name == "v_readlane_b32" {
                        match v.src.first() {
                            Some(Operand::Vector { reg, .. }) => Some(*reg),
                            _ => None,
                        }
                    } else {
                        match v.dst {
                            Some(Operand::Vector { reg, .. }) => Some(reg),
                            _ => None,
                        }
                    };
                    let lane = v.src.get(1).and_then(|o| super::execflow::const_lane(o, true))?;
                    if !vreg.is_some_and(|r| self.lane_regs.get(&r).is_some_and(|lr| lr.pure)) {
                        return None;
                    }
                    if name == "v_writelane_b32"
                        && let Some(r) = vreg
                    {
                        arm_w.lanes.insert((r, lane));
                        arm_w.vgpr[usize::from(r)] = true;
                        local_u_vgpr[usize::from(r)] = false;
                    }
                    continue;
                }
                if name.starts_with("v_permlane") {
                    // Only allow v_permlanex16_b32 if part of a recognized reduction butterfly!
                    if !reds
                        .values()
                        .any(|a| matches!(a, super::reduce::Act::Settle { .. }))
                    {
                        return None;
                    }
                }
                if let Fields::Valu(v) = &fields {
                    if let Some(dpp) = v.dpp {
                        // Allow strictly intra-16-lane-row DPP ops (never cross 32-lane halves).
                        let intra_row = match dpp {
                            crate::gfx10::Dpp::Row { ctrl, .. } => {
                                ctrl <= 0xFF
                                    || matches!(
                                        ctrl,
                                        0x101..=0x10F
                                            | 0x111..=0x11F
                                            | 0x121..=0x12F
                                            | 0x140
                                            | 0x141
                                            | 0x150..=0x16F
                                    )
                            }
                            crate::gfx10::Dpp::Lanes { .. } => true,
                        };
                        if !intra_row {
                            return None;
                        }
                    }
                    let is_u_write = is_all_equal
                        && name == "v_mov_b32"
                        && v.dpp.is_none()
                        && v.sdwa.is_none()
                        && matches!(
                            v.src.first(),
                            Some(Operand::Scalar { .. } | Operand::Const(_) | Operand::Literal(_))
                        );
                    if let Some(d) = &v.dst {
                        mark_vgpr_w(d, is_u_write, arm_w, &mut local_u_vgpr);
                    }
                    if name == "v_swap_b32" {
                        for s in &v.src {
                            mark_vgpr_w(s, false, arm_w, &mut local_u_vgpr);
                        }
                    }
                } else if let Fields::Image { data, addr, .. } = &fields {
                    let coords_u = is_all_equal
                        && addr.iter().all(|o| match *o {
                            Operand::Vector { reg, dwords } => (0..dwords.max(1)).all(|d| {
                                let r = usize::from(reg) + usize::from(d);
                                r < 256 && local_u_vgpr[r]
                            }),
                            _ => true,
                        });
                    mark_vgpr_w(data, coords_u, arm_w, &mut local_u_vgpr);
                } else if let Fields::Buffer { data: Some(d), .. } = &fields {
                    mark_vgpr_w(d, false, arm_w, &mut local_u_vgpr);
                } else if let Fields::Flat { dst: Some(d), .. } = &fields {
                    mark_vgpr_w(d, false, arm_w, &mut local_u_vgpr);
                } else if let Fields::Ds { dst: Some(d), .. } = &fields {
                    mark_vgpr_w(d, false, arm_w, &mut local_u_vgpr);
                } else if let Fields::Vintrp { dst, .. } = &fields {
                    mark_vgpr_w(dst, false, arm_w, &mut local_u_vgpr);
                }
            }
            match pending_red {
                Some((s_res, ident, v_src, true)) => Some(Some((s_res, ident, v_src))),
                Some(_) => None,
                None => Some(None),
            }
        };

        let block_narrows_scalar_key = |b: usize, s_res: usize, v_src: u8| -> bool {
            for inst in &self.cfg.blocks[b].insts {
                let name = inst.name().unwrap_or("");
                let fields = inst.fields(true);
                if matches!(name, "v_cmpx_eq_i32" | "v_cmpx_eq_u32")
                    && let Fields::Valu(v) = &fields
                    && v.dpp.is_none()
                    && v.sdwa.is_none()
                    && v.abs == 0
                    && v.neg == 0
                    && v.src.len() >= 2
                {
                    let eq_pair = match (v.src[0], v.src[1]) {
                        (Operand::Scalar { code: sc, .. }, Operand::Vector { reg: vr, .. })
                        | (Operand::Vector { reg: vr, .. }, Operand::Scalar { code: sc, .. }) => {
                            usize::from(sc & 0x7F) == s_res && vr == v_src
                        }
                        _ => false,
                    };
                    if eq_pair {
                        return true;
                    }
                }
                let mut sr = [false; 128];
                let mut sw = [false; 128];
                collect_sgpr_rw(&fields, name, &mut sr, &mut sw);
                if sr[s_res] || sw[s_res] {
                    return false;
                }
            }
            false
        };

        type CheckBlock<'a> = dyn Fn(usize, bool, &mut WriteLog, &mut HashSet<usize>) -> Option<Option<(usize, u32, u8)>> + 'a;

        fn validate_region(
            r: &Region,
            is_all_equal: bool,
            check_block: &CheckBlock<'_>,
            block_narrows: &dyn Fn(usize, usize, u8) -> bool,
            arm_w: &mut WriteLog,
            arm_scc64: &mut HashSet<usize>,
            arm_vcc_br: &mut HashSet<usize>,
        ) -> bool {
            match r {
                Region::Block(b) => {
                    check_block(*b, is_all_equal, arm_w, arm_scc64).is_some_and(|p| p.is_none())
                }
                Region::Break | Region::Continue | Region::Exit(_) => true,
                Region::Return | Region::End(_) => false,
                Region::Seq(items) => {
                    for (idx, item) in items.iter().enumerate() {
                        if let Region::If {
                            header: h,
                            cond_op: "s_cbranch_scc1",
                            then_body: tb,
                            else_body: None,
                        } = item
                            && matches!(tb.as_ref(), Region::Break | Region::Exit(_))
                            && let Some(Some((s_res, _ident, v_src))) =
                                check_block(*h, is_all_equal, arm_w, arm_scc64)
                        {
                            let Some(next_blk) = items.get(idx + 1).and_then(region_entry_block)
                            else {
                                return false;
                            };
                            if !block_narrows(next_blk, s_res, v_src) {
                                return false;
                            }
                            continue;
                        }
                        if !validate_region(
                            item,
                            is_all_equal,
                            check_block,
                            block_narrows,
                            arm_w,
                            arm_scc64,
                            arm_vcc_br,
                        ) {
                            return false;
                        }
                    }
                    true
                }
                Region::Dispatch(arms) => arms.iter().all(|a| {
                    validate_region(
                        a,
                        is_all_equal,
                        check_block,
                        block_narrows,
                        arm_w,
                        arm_scc64,
                        arm_vcc_br,
                    )
                }),
                Region::Loop(body) => validate_region(
                    body,
                    is_all_equal,
                    check_block,
                    block_narrows,
                    arm_w,
                    arm_scc64,
                    arm_vcc_br,
                ),
                Region::If {
                    header: h,
                    cond_op: cop,
                    then_body: tb,
                    else_body: eb,
                } => {
                    if matches!(*cop, "s_cbranch_vccz" | "s_cbranch_vccnz") {
                        arm_vcc_br.insert(*h);
                    }
                    if check_block(*h, is_all_equal, arm_w, arm_scc64).is_none_or(|p| p.is_some()) {
                        return false;
                    }
                    validate_region(
                        tb,
                        is_all_equal,
                        check_block,
                        block_narrows,
                        arm_w,
                        arm_scc64,
                        arm_vcc_br,
                    ) && eb.as_deref().is_none_or(|e| {
                        validate_region(
                            e,
                            is_all_equal,
                            check_block,
                            block_narrows,
                            arm_w,
                            arm_scc64,
                            arm_vcc_br,
                        )
                    })
                }
            }
        }

        if !validate_region(
            all_eq_arm,
            true,
            &check_block,
            &block_narrows_scalar_key,
            &mut arm_w,
            &mut arm_scc64,
            &mut arm_vcc_br,
        ) || !validate_region(
            mixed_arm,
            false,
            &check_block,
            &block_narrows_scalar_key,
            &mut arm_w,
            &mut arm_scc64,
            &mut arm_vcc_br,
        ) {
            return false;
        }

        saved_exec_pairs.retain(|&p| !arm_w.sgpr[p] && !arm_w.sgpr[p + 1]);
        let step_blk_exec_ok = |b: usize, mut cur_ok: bool| -> bool {
            for inst in &self.cfg.blocks[b].insts {
                let name = inst.name().unwrap_or("");
                let fields = inst.fields(true);
                if name == "s_mov_b64"
                    && let Fields::Sop {
                        dst: Some(Operand::Scalar { code: 126, .. }),
                        src,
                        ..
                    } = &fields
                    && let Some(Operand::Scalar {
                        code: sc,
                        dwords: 2,
                    }) = src.first()
                {
                    let p = usize::from(sc & 0x7F);
                    if saved_exec_pairs.contains(&p) {
                        cur_ok = true;
                        continue;
                    }
                }
                let mut sr = [false; 128];
                let mut sw = [false; 128];
                collect_sgpr_rw(&fields, name, &mut sr, &mut sw);
                if sw[126] || sw[127] {
                    cur_ok = false;
                }
            }
            cur_ok
        };
        fn arm_restores_exec(
            r: &Region,
            step_blk: &dyn Fn(usize, bool) -> bool,
            cur_ok: bool,
        ) -> Option<bool> {
            match r {
                Region::Block(b) => Some(step_blk(*b, cur_ok)),
                Region::Break | Region::Continue | Region::Exit(_) => None,
                Region::Return | Region::End(_) => Some(false),
                Region::Seq(items) => {
                    let mut ok = cur_ok;
                    for item in items {
                        {
                            let next_ok = arm_restores_exec(item, step_blk, ok)?;
                            ok = next_ok
                        }
                    }
                    Some(ok)
                }
                Region::If {
                    header: h,
                    then_body: tb,
                    else_body: eb,
                    ..
                } => {
                    let h_ok = step_blk(*h, cur_ok);
                    let t = arm_restores_exec(tb, step_blk, h_ok);
                    let e = match eb.as_deref() {
                        Some(er) => arm_restores_exec(er, step_blk, h_ok),
                        None => Some(h_ok),
                    };
                    match (t, e) {
                        (Some(a), Some(b)) => Some(a && b),
                        (Some(a), None) | (None, Some(a)) => Some(a),
                        (None, None) => None,
                    }
                }
                Region::Loop(_) => Some(false),
                Region::Dispatch(arms) => {
                    let mut any = false;
                    let mut all_ok = true;
                    for a in arms {
                        if let Some(ok) = arm_restores_exec(a, step_blk, false) {
                            any = true;
                            all_ok &= ok;
                        }
                    }
                    any.then_some(all_ok)
                }
            }
        }
        if arm_restores_exec(all_eq_arm, &step_blk_exec_ok, true) != Some(true)
            || arm_restores_exec(mixed_arm, &step_blk_exec_ok, true) != Some(true)
        {
            return false;
        }

        arm_w.sgpr[s_pick] = true;
        arm_w.sgpr[106] = true;
        arm_w.sgpr[107] = true;
        for c in 0..126 {
            if arm_w.sgpr[c] {
                pre_st.sgpr[c] = HalfTaint::Divergent;
                pre_st.z_depth[c] = 0;
                pre_st.val_id[c] = 0;
                pre_st.uniform_bool_mask[c] = false;
                pre_st.known_nz[c] = false;
                pre_st.const_val[c] = None;
                pre_st.bool01[c] = false;
            }
        }
        if arm_w.scc {
            pre_st.scc = SccTaint::Divergent;
            pre_st.scc_bool_vid = 0;
        } else if let SccTaint::MaskPairNz { reg, .. } = pre_st.scc {
            let r = usize::from(reg);
            if arm_w.sgpr[r] || arm_w.sgpr[r + 1] {
                pre_st.scc = SccTaint::Divergent;
            }
        }
        for &key in &arm_w.lanes {
            pre_st.lanes.insert(key, (HalfTaint::Divergent, 0, 0, 0));
        }
        for r in 0..256 {
            if arm_w.vgpr[r] {
                pre_st.vgpr_u_exec[r] = 0;
            }
        }

        *state = pre_st;
        writes.merge_from(&pre_w);
        writes.merge_from(&arm_w);
        meta.scc64.extend(pre_scc);
        meta.scc64.extend(arm_scc64);
        meta.local_vcc_branches.insert(header);
        meta.local_vcc_branches.extend(arm_vcc_br);
        true
    }

    /// A tail-duplicated `s_cbranch_execz` + inner `MaskPairNz` early-out diamond: `cfg.structure()` copied the merge suffix `R_tail` into both arms.
    #[allow(clippy::too_many_arguments)]
    fn try_step_tail_dup_execz_if(
        &self,
        then_is_zero: bool,
        then_body: &Region,
        else_body: &Region,
        state: &mut HalfState,
        tracker: &mut HalfTracker,
        writes: &mut WriteLog,
        meta: &mut LocalHalfMeta,
        guard_depth: u32,
    ) -> bool {
        fn flatten(r: &Region) -> &[Region] {
            match r {
                Region::Seq(v) => v.as_slice(),
                other => std::slice::from_ref(other),
            }
        }
        fn split_suffix<'a>(hay: &'a Region, suf: &Region) -> Option<&'a [Region]> {
            let h = flatten(hay);
            let s = flatten(suf);
            if !s.is_empty() && h.len() >= s.len() && h[h.len() - s.len()..] == *s {
                Some(&h[..h.len() - s.len()])
            } else {
                None
            }
        }

        let (zero_arm, nz_arm) = if then_is_zero {
            (then_body, else_body)
        } else {
            (else_body, then_body)
        };
        if region_is_empty(zero_arm) {
            return false;
        }
        let nz_items = flatten(nz_arm);
        let Some((last_item, prefix_items)) = nz_items.split_last() else {
            return false;
        };
        let Region::If {
            header: h2,
            cond_op: op2,
            then_body: t2,
            else_body: e2,
        } = last_item
        else {
            return false;
        };
        if !matches!(*op2, "s_cbranch_scc0" | "s_cbranch_scc1") {
            return false;
        }
        let h2_then_is_zero = *op2 == "s_cbranch_scc0";
        let (stay_prefix, skip_arm_opt): (&[Region], Option<&Region>) = if !h2_then_is_zero {
            let Some(pref) = split_suffix(t2, zero_arm) else {
                return false;
            };
            (pref, e2.as_deref())
        } else {
            let Some(e2r) = e2.as_deref() else {
                return false;
            };
            let Some(pref) = split_suffix(e2r, zero_arm) else {
                return false;
            };
            (pref, Some(t2.as_ref()))
        };

        let d_next = guard_depth + 1;
        let exec_vid = state.val_id[126];
        if exec_vid == 0 || !state.sgpr[126].is_exact_mask() || !state.sgpr[127].is_exact_mask() {
            return false;
        }

        let mut nz_st = state.clone();
        if nz_st.z_depth[126].min(nz_st.z_depth[127]) >= guard_depth {
            let (v0, v1) = (nz_st.val_id[126], nz_st.val_id[127]);
            nz_st.z_depth[126] = nz_st.z_depth[126].max(d_next);
            nz_st.z_depth[127] = nz_st.z_depth[127].max(d_next);
            if v0 != 0 && v1 != 0 {
                for c in 0..125 {
                    if nz_st.val_id[c] == v0
                        && nz_st.val_id[c + 1] == v1
                        && nz_st.z_depth[c].min(nz_st.z_depth[c + 1]) >= guard_depth
                    {
                        nz_st.z_depth[c] = nz_st.z_depth[c].max(d_next);
                        nz_st.z_depth[c + 1] = nz_st.z_depth[c + 1].max(d_next);
                    }
                }
            }
        }
        nz_st.exec_known_nz = true;
        nz_st.known_nz[126] = true;
        nz_st.known_nz[127] = true;

        let mut tmp_meta = LocalHalfMeta::default();
        let mut p_w = WriteLog::default();
        for item in prefix_items {
            match self.step_region(item, &mut nz_st, tracker, &mut p_w, &mut tmp_meta, d_next, false, None) {
                Some(false) => {}
                _ => return false,
            }
        }
        if !self.step_block_insts(*h2, &mut nz_st, tracker, &mut p_w, &mut tmp_meta.scc64, d_next) {
            return false;
        }
        let SccTaint::MaskPairNz { reg: r, inst_off } = nz_st.scc else {
            return false;
        };
        let rc = usize::from(r);
        if rc >= 125 {
            return false;
        }
        if !state.sgpr[rc].is_exact_mask()
            || !state.sgpr[rc + 1].is_exact_mask()
            || state.z_depth[rc].min(state.z_depth[rc + 1]) < guard_depth
            || state.val_id[rc] == 0
            || state.val_id[rc + 1] == 0
            || nz_st.eq_when_zero[rc] != (exec_vid, state.val_id[rc])
            || nz_st.eq_when_zero[rc + 1] != (exec_vid, state.val_id[rc + 1])
            || nz_st.val_id[rc] == 0
        {
            return false;
        }
        let nz_r_vid = nz_st.val_id[rc];
        tmp_meta.scc64.insert(inst_off);

        let boost_pair_z = |st: &mut HalfState, base: usize, d: u32| {
            let (v0, v1) = (st.val_id[base], st.val_id[base + 1]);
            st.z_depth[base] = st.z_depth[base].max(d);
            st.z_depth[base + 1] = st.z_depth[base + 1].max(d);
            if v0 != 0 && v1 != 0 {
                for c in 0..125 {
                    if st.val_id[c] == v0 && st.val_id[c + 1] == v1 {
                        st.z_depth[c] = st.z_depth[c].max(d);
                        st.z_depth[c + 1] = st.z_depth[c + 1].max(d);
                    }
                }
            }
        };

        // Path 3: `skip` (`inner_exec != 0 && s[rc:rc+1] == 0`), skips `R_tail`.
        let mut skip_st = nz_st.clone();
        boost_pair_z(&mut skip_st, rc, d_next);
        skip_st.known_nz[rc] = false;
        skip_st.known_nz[rc + 1] = false;
        let mut skip_w = p_w.clone();
        if let Some(sk) = skip_arm_opt {
            match self.step_region(sk, &mut skip_st, tracker, &mut skip_w, &mut tmp_meta, d_next, false, None) {
                Some(false) => {}
                _ => return false,
            }
        }

        // Path 2: `stay` (`inner_exec != 0 && s[rc:rc+1] != 0`), runs `stay_prefix` + `R_tail`.
        let mut stay_st = nz_st;
        boost_pair_z(&mut stay_st, rc, d_next);
        stay_st.known_nz[rc] = true;
        stay_st.known_nz[rc + 1] = true;
        let mut stay_w = p_w;
        for item in stay_prefix {
            match self.step_region(item, &mut stay_st, tracker, &mut stay_w, &mut tmp_meta, d_next, false, None) {
                Some(false) => {}
                _ => return false,
            }
        }
        match self.step_region(zero_arm, &mut stay_st, tracker, &mut stay_w, &mut tmp_meta, d_next, false, None) {
            Some(false) => {}
            _ => return false,
        }

        // Path 1: `zero` (`inner_exec == 0`), runs `R_tail` directly; any half that skips
        // `R_tail` took Path 3 (`s[rc:rc+1] == 0`), so `s[rc:rc+1]` has `z_depth >= d_next`.
        let mut zero_st = state.clone();
        if zero_st.z_depth[126].min(zero_st.z_depth[127]) >= guard_depth {
            zero_st.z_depth[126] = zero_st.z_depth[126].max(d_next);
            zero_st.z_depth[127] = zero_st.z_depth[127].max(d_next);
        }
        zero_st.exec_known_nz = false;
        zero_st.known_nz[126] = false;
        zero_st.known_nz[127] = false;
        boost_pair_z(&mut zero_st, rc, d_next);
        let mut zero_w = WriteLog::default();
        match self.step_region(zero_arm, &mut zero_st, tracker, &mut zero_w, &mut tmp_meta, d_next, false, None) {
            Some(false) => {}
            _ => return false,
        }

        meta.scc64.extend(tmp_meta.scc64);
        meta.guarded_waterfalls.extend(tmp_meta.guarded_waterfalls);
        meta.local_vcc_branches.extend(tmp_meta.local_vcc_branches);
        writes.merge_from(&zero_w);
        writes.merge_from(&stay_w);
        writes.merge_from(&skip_w);

        let mut merged = state.clone();
        let exec_same_val = zero_st.val_id[126] != 0
            && zero_st.val_id[126] == stay_st.val_id[126]
            && zero_st.val_id[126] == skip_st.val_id[126]
            && zero_st.val_id[127] != 0
            && zero_st.val_id[127] == stay_st.val_id[127]
            && zero_st.val_id[127] == skip_st.val_id[127];
        let exec_zero_guarded = zero_st.sgpr[126].is_exact_mask()
            && zero_st.sgpr[127].is_exact_mask()
            && stay_st.sgpr[126].is_exact_mask()
            && stay_st.sgpr[127].is_exact_mask()
            && skip_st.sgpr[126].is_exact_mask()
            && skip_st.sgpr[127].is_exact_mask()
            && zero_st.z_depth[126].min(zero_st.z_depth[127]) >= d_next
            && stay_st.z_depth[126].min(stay_st.z_depth[127]) >= d_next
            && skip_st.z_depth[126].min(skip_st.z_depth[127]) >= d_next;
        if exec_same_val {
            let et = zero_st.sgpr[126]
                .join(stay_st.sgpr[126])
                .join(skip_st.sgpr[126])
                .join(zero_st.sgpr[127])
                .join(stay_st.sgpr[127])
                .join(skip_st.sgpr[127]);
            merged.sgpr[126] = et;
            merged.sgpr[127] = et;
            merged.z_depth[126] = zero_st.z_depth[126]
                .min(stay_st.z_depth[126])
                .min(skip_st.z_depth[126])
                .min(guard_depth);
            merged.z_depth[127] = zero_st.z_depth[127]
                .min(stay_st.z_depth[127])
                .min(skip_st.z_depth[127])
                .min(guard_depth);
            merged.val_id[126] = zero_st.val_id[126];
            merged.val_id[127] = zero_st.val_id[127];
            merged.exec_mask_id = zero_st.exec_mask_id;
            merged.exec_known_nz =
                zero_st.exec_known_nz && stay_st.exec_known_nz && skip_st.exec_known_nz;
        } else if exec_zero_guarded {
            merged.sgpr[126] = HalfTaint::Mask;
            merged.sgpr[127] = HalfTaint::Mask;
            merged.z_depth[126] = zero_st.z_depth[126]
                .min(stay_st.z_depth[126])
                .min(skip_st.z_depth[126])
                .min(guard_depth);
            merged.z_depth[127] = zero_st.z_depth[127]
                .min(stay_st.z_depth[127])
                .min(skip_st.z_depth[127])
                .min(guard_depth);
            merged.val_id[126] = 0;
            merged.val_id[127] = 0;
            merged.exec_mask_id = tracker.fresh();
            merged.exec_known_nz = false;
        } else {
            merged.sgpr[126] = HalfTaint::Divergent;
            merged.sgpr[127] = HalfTaint::Divergent;
            merged.z_depth[126] = 0;
            merged.z_depth[127] = 0;
            merged.val_id[126] = 0;
            merged.val_id[127] = 0;
            merged.exec_mask_id = 0;
            merged.exec_known_nz = false;
        }
        merged.known_nz[126] = merged.exec_known_nz;
        merged.known_nz[127] = merged.exec_known_nz;
        merged.exec_gen = tracker.fresh();

        for r in 0..256 {
            if zero_w.vgpr[r] || stay_w.vgpr[r] || skip_w.vgpr[r] {
                merged.vgpr_u_exec[r] = 0;
            }
        }
        for c in 0..126 {
            if !(zero_w.sgpr[c] || stay_w.sgpr[c] || skip_w.sgpr[c]) {
                continue;
            }
            if zero_st.val_id[c] != 0
                && zero_st.val_id[c] == stay_st.val_id[c]
                && zero_st.val_id[c] == skip_st.val_id[c]
                && zero_st.parity[c] == stay_st.parity[c]
                && zero_st.parity[c] == skip_st.parity[c]
            {
                merged.sgpr[c] = zero_st.sgpr[c]
                    .join(stay_st.sgpr[c])
                    .join(skip_st.sgpr[c]);
                merged.parity[c] = zero_st.parity[c];
                merged.z_depth[c] = zero_st.z_depth[c]
                    .min(stay_st.z_depth[c])
                    .min(skip_st.z_depth[c])
                    .min(guard_depth);
                merged.val_id[c] = zero_st.val_id[c];
                merged.uniform_bool_mask[c] = zero_st.uniform_bool_mask[c]
                    && stay_st.uniform_bool_mask[c]
                    && skip_st.uniform_bool_mask[c];
                merged.known_nz[c] =
                    zero_st.known_nz[c] && stay_st.known_nz[c] && skip_st.known_nz[c];
                merged.const_val[c] = if zero_st.const_val[c] == stay_st.const_val[c]
                    && zero_st.const_val[c] == skip_st.const_val[c]
                {
                    zero_st.const_val[c]
                } else {
                    None
                };
                merged.bool01[c] =
                    zero_st.bool01[c] && stay_st.bool01[c] && skip_st.bool01[c];
            } else if zero_st.const_val[c].is_some()
                && zero_st.const_val[c] == stay_st.const_val[c]
                && zero_st.const_val[c] == skip_st.const_val[c]
            {
                let cv = zero_st.const_val[c].unwrap();
                merged.sgpr[c] = HalfTaint::Uniform;
                merged.parity[c] = (c & 1) as u8;
                merged.z_depth[c] = if cv == 0 { u32::MAX } else { 0 };
                merged.val_id[c] = tracker.fresh();
                merged.uniform_bool_mask[c] = false;
                merged.known_nz[c] = false;
                merged.const_val[c] = Some(cv);
                merged.bool01[c] = matches!(cv, 0 | 1);
            } else if !skip_w.sgpr[c]
                && state.val_id[c] != 0
                && stay_st.eq_when_zero[c] == (nz_r_vid, state.val_id[c])
                && zero_st.parity[c] == (c & 1) as u8
                && stay_st.parity[c] == (c & 1) as u8
                && state.parity[c] == (c & 1) as u8
                && {
                    let jt = zero_st.sgpr[c].join(stay_st.sgpr[c]).join(state.sgpr[c]);
                    jt != HalfTaint::Divergent
                        && (jt.is_exact_mask() || matches!(jt, HalfTaint::MaskIfExec(_)))
                }
            {
                let jt = zero_st.sgpr[c].join(stay_st.sgpr[c]).join(state.sgpr[c]);
                merged.sgpr[c] = if jt == HalfTaint::Uniform {
                    HalfTaint::Mask
                } else {
                    jt
                };
                merged.parity[c] = (c & 1) as u8;
                merged.z_depth[c] = zero_st.z_depth[c]
                    .min(stay_st.z_depth[c])
                    .min(state.z_depth[c])
                    .min(guard_depth);
                merged.val_id[c] = 0;
                merged.uniform_bool_mask[c] = false;
                merged.known_nz[c] = false;
                merged.const_val[c] = None;
                merged.bool01[c] = false;
                merged.eq_when_zero[c] = (0, 0);
                merged.zero_when_zero[c] = 0;
            } else {
                merged.sgpr[c] = HalfTaint::Divergent;
                merged.parity[c] = (c & 1) as u8;
                merged.z_depth[c] = 0;
                merged.val_id[c] = 0;
                merged.uniform_bool_mask[c] = false;
                merged.known_nz[c] = false;
                merged.const_val[c] = None;
                merged.bool01[c] = false;
                merged.eq_when_zero[c] = (0, 0);
                merged.zero_when_zero[c] = 0;
            }
        }
        if zero_w.scc || stay_w.scc || skip_w.scc {
            merged.scc = SccTaint::Divergent;
            merged.scc_bool_vid = 0;
        }
        for &key in zero_w.lanes.iter().chain(stay_w.lanes.iter()).chain(skip_w.lanes.iter()) {
            merged.lanes.insert(key, (HalfTaint::Divergent, 0, 0, 0));
        }
        *state = merged;
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn step_region(
        &self,
        region: &Region,
        state: &mut HalfState,
        tracker: &mut HalfTracker,
        writes: &mut WriteLog,
        meta: &mut LocalHalfMeta,
        guard_depth: u32,
        can_break_diverged: bool,
        loop_ctx: Option<&mut LoopRunCtx>,
    ) -> Option<bool> {
        match region {
            Region::Block(b) => {
                if !self.step_block_insts(*b, state, tracker, writes, &mut meta.scc64, guard_depth)
                {
                    return None;
                }
                Some(false)
            }
            Region::End(b) => {
                if !self.allow_early_exit || (loop_ctx.is_some() && guard_depth > 0) {
                    return None;
                }
                if !self.step_block_insts(*b, state, tracker, writes, &mut meta.scc64, guard_depth)
                {
                    return None;
                }
                Some(true)
            }
            Region::Return => {
                if !self.allow_early_exit || (loop_ctx.is_some() && guard_depth > 0) {
                    return None;
                }
                Some(true)
            }
            Region::Break => {
                let lc = loop_ctx?;
                if guard_depth > lc.entry_guard_depth {
                    if !can_break_diverged {
                        return None;
                    }
                    lc.diverged_exit = true;
                    let mut bs = state.clone();
                    bs.collapse_diverged_depth(guard_depth, lc.entry_guard_depth);
                    lc.break_states.push(bs);
                } else {
                    lc.break_states.push(state.clone());
                }
                Some(true)
            }
            Region::Continue => {
                let lc = loop_ctx?;
                if guard_depth > lc.entry_guard_depth {
                    lc.diverged_exit = true;
                    for r in (0..=126usize).step_by(2) {
                        let zd = state.z_depth[r].min(state.z_depth[r + 1]);
                        if zd >= guard_depth && zd != u32::MAX {
                            let r8 = r as u8;
                            if !lc.zero_mask_regs.contains(&r8) {
                                lc.zero_mask_regs.push(r8);
                            }
                        }
                    }
                    let mut cs = state.clone();
                    cs.collapse_diverged_depth(guard_depth, lc.entry_guard_depth);
                    lc.cont_states.push(cs);
                } else {
                    lc.cont_states.push(state.clone());
                }
                Some(true)
            }
            Region::Exit(e) => {
                let lc = loop_ctx?;
                if guard_depth > lc.entry_guard_depth {
                    if !can_break_diverged {
                        return None;
                    }
                    lc.diverged_exit = true;
                    let mut bs = state.clone();
                    bs.collapse_diverged_depth(guard_depth, lc.entry_guard_depth);
                    lc.exit_states.entry(*e).or_default().push(bs.clone());
                    lc.break_states.push(bs);
                } else {
                    lc.exit_states.entry(*e).or_default().push(state.clone());
                    lc.break_states.push(state.clone());
                }
                Some(true)
            }
            Region::Seq(items) => {
                let mut lc = loop_ctx;
                for item in items {
                    let eff_guard = guard_depth.max(state.exit_exec_depth);
                    let ended = self.step_region(
                        item,
                        state,
                        tracker,
                        writes,
                        meta,
                        eff_guard,
                        can_break_diverged,
                        lc.as_deref_mut(),
                    )?;
                    if ended {
                        return Some(true);
                    }
                }
                Some(false)
            }
            Region::Dispatch(arms) => {
                let mut lc = loop_ctx;
                let pending = state.pending_dispatch.take();
                let (arm_gd, was_div, exit_map) = match pending {
                    Some((d_disp, true, map)) => (d_disp, true, Some(map)),
                    Some((_, false, map)) => (guard_depth, false, Some(map)),
                    None => (guard_depth, false, None),
                };
                let mut fell: Vec<HalfState> = Vec::new();
                for (arm_idx, arm) in arms.iter().enumerate() {
                    let mut arm_st = if let Some(ref map) = exit_map {
                        if let Some(es) = map.get(&(arm_idx as u32)) {
                            es.clone()
                        } else {
                            continue;
                        }
                    } else {
                        state.clone()
                    };
                    let mut arm_w = WriteLog::default();
                    let ended = self.step_region(
                        arm,
                        &mut arm_st,
                        tracker,
                        &mut arm_w,
                        meta,
                        arm_gd,
                        can_break_diverged,
                        lc.as_deref_mut(),
                    )?;
                    writes.merge_from(&arm_w);
                    if !ended {
                        if was_div {
                            // Any SGPR/lane written inside a diverged Dispatch arm may differ
                            // from another arm executed by the partner half-warp.
                            for c in 0..126 {
                                if arm_w.sgpr[c] {
                                    arm_st.sgpr[c] = HalfTaint::Divergent;
                                    arm_st.z_depth[c] = 0;
                                    arm_st.val_id[c] = 0;
                                    arm_st.uniform_bool_mask[c] = false;
                                    arm_st.known_nz[c] = false;
                                    arm_st.const_val[c] = None;
                                }
                            }
                            if arm_w.scc {
                                arm_st.scc = SccTaint::Divergent;
                            }
                            for &key in &arm_w.lanes {
                                arm_st.lanes.insert(key, (HalfTaint::Divergent, 0, 0, 0));
                            }
                            arm_st.clamp_z_depth(guard_depth);
                        }
                        fell.push(arm_st);
                    }
                }
                if fell.is_empty() {
                    Some(true)
                } else {
                    let fallback_eid = tracker.fresh();
                    let mut joined = fell[0].clone();
                    for s in &fell[1..] {
                        joined = joined.join(s, fallback_eid);
                    }
                    if was_div {
                        let mut merged = state.clone();
                        for c in 0..128 {
                            if merged.sgpr[c] != joined.sgpr[c] {
                                merged.sgpr[c] = merged.sgpr[c].join(joined.sgpr[c]);
                            }
                            merged.z_depth[c] = merged.z_depth[c].min(joined.z_depth[c]);
                            if merged.val_id[c] != joined.val_id[c] {
                                merged.val_id[c] = 0;
                            }
                            merged.uniform_bool_mask[c] &= joined.uniform_bool_mask[c];
                            merged.known_nz[c] &= joined.known_nz[c];
                            if merged.const_val[c] != joined.const_val[c] {
                                merged.const_val[c] = None;
                            }
                        }
                        if merged.scc != joined.scc {
                            merged.scc = SccTaint::Divergent;
                        }
                        for r in 0..256 {
                            if merged.vgpr_u_exec[r] != joined.vgpr_u_exec[r] {
                                merged.vgpr_u_exec[r] = 0;
                            }
                        }
                        merged.exec_known_nz &= joined.exec_known_nz;
                        *state = merged;
                    } else {
                        *state = joined;
                    }
                    Some(false)
                }
            }
            Region::If {
                header,
                cond_op,
                then_body,
                else_body,
            } => {
                if let Some(else_r) = else_body.as_deref()
                    && self.try_step_all_equal_if(
                        *header,
                        cond_op,
                        then_body,
                        else_r,
                        state,
                        tracker,
                        writes,
                        meta,
                        guard_depth,
                    )
                {
                    return Some(false);
                }
                if !self.step_block_insts(
                    *header,
                    state,
                    tracker,
                    writes,
                    &mut meta.scc64,
                    guard_depth,
                ) {
                    return None;
                }
                enum BranchKind {
                    Uniform,
                    /// `then_is_zero`: true if `taken` (`then_body`) runs when `my_word(mask) == 0`.
                    /// `mask_pair`: `None` for `EXEC` (or `vcc` uniform-pred mask), or
                    /// `Some((reg, inst_off))` for `SccTaint::MaskPairNz { reg, inst_off }`.
                    ExecZero {
                        then_is_zero: bool,
                        is_vcc_pred: bool,
                        mask_pair: Option<(u8, usize)>,
                    },
                }
                let kind = match *cond_op {
                    "s_cbranch_execz" => BranchKind::ExecZero {
                        then_is_zero: true,
                        is_vcc_pred: false,
                        mask_pair: None,
                    },
                    "s_cbranch_execnz" => BranchKind::ExecZero {
                        then_is_zero: false,
                        is_vcc_pred: false,
                        mask_pair: None,
                    },
                    "s_cbranch_scc0" => match state.scc {
                        SccTaint::Uniform => BranchKind::Uniform,
                        SccTaint::MaskExecNz => BranchKind::ExecZero {
                            then_is_zero: true,
                            is_vcc_pred: false,
                            mask_pair: None,
                        },
                        SccTaint::UniformPredNz(e0)
                            if e0 != 0 && tracker.exec_is_subset_of(state.exec_mask_id, e0) =>
                        {
                            if state.exec_known_nz && e0 == state.exec_mask_id {
                                BranchKind::Uniform
                            } else {
                                BranchKind::ExecZero {
                                    then_is_zero: true,
                                    is_vcc_pred: true,
                                    mask_pair: None,
                                }
                            }
                        }
                        SccTaint::MaskPairNz { reg, inst_off } => BranchKind::ExecZero {
                            then_is_zero: true,
                            is_vcc_pred: false,
                            mask_pair: Some((reg, inst_off)),
                        },
                        SccTaint::UniformPredNz(_)
                        | SccTaint::Waterfall
                        | SccTaint::Divergent => return None,
                    },
                    "s_cbranch_scc1" => match state.scc {
                        SccTaint::Uniform => BranchKind::Uniform,
                        SccTaint::MaskExecNz => BranchKind::ExecZero {
                            then_is_zero: false,
                            is_vcc_pred: false,
                            mask_pair: None,
                        },
                        SccTaint::UniformPredNz(e0)
                            if e0 != 0 && tracker.exec_is_subset_of(state.exec_mask_id, e0) =>
                        {
                            if state.exec_known_nz && e0 == state.exec_mask_id {
                                BranchKind::Uniform
                            } else {
                                BranchKind::ExecZero {
                                    then_is_zero: false,
                                    is_vcc_pred: true,
                                    mask_pair: None,
                                }
                            }
                        }
                        SccTaint::MaskPairNz { reg, inst_off } => BranchKind::ExecZero {
                            then_is_zero: false,
                            is_vcc_pred: false,
                            mask_pair: Some((reg, inst_off)),
                        },
                        SccTaint::UniformPredNz(_)
                        | SccTaint::Waterfall
                        | SccTaint::Divergent => return None,
                    },
                    "s_cbranch_vccz" => {
                        if state.sgpr[106] == HalfTaint::Uniform
                            && state.sgpr[107] == HalfTaint::Uniform
                        {
                            BranchKind::Uniform
                        } else if let (
                            HalfTaint::UniformPredMask(e0),
                            HalfTaint::UniformPredMask(e1),
                        ) = (state.sgpr[106], state.sgpr[107])
                            && e0 != 0
                            && e0 == e1
                            && tracker.exec_is_subset_of(state.exec_mask_id, e0)
                        {
                            meta.local_vcc_branches.insert(*header);
                            if state.exec_known_nz && e0 == state.exec_mask_id {
                                BranchKind::Uniform
                            } else {
                                BranchKind::ExecZero {
                                    then_is_zero: true,
                                    is_vcc_pred: true,
                                    mask_pair: None,
                                }
                            }
                        } else {
                            return None;
                        }
                    }
                    "s_cbranch_vccnz" => {
                        if state.sgpr[106] == HalfTaint::Uniform
                            && state.sgpr[107] == HalfTaint::Uniform
                        {
                            BranchKind::Uniform
                        } else if let (
                            HalfTaint::UniformPredMask(e0),
                            HalfTaint::UniformPredMask(e1),
                        ) = (state.sgpr[106], state.sgpr[107])
                            && e0 != 0
                            && e0 == e1
                            && tracker.exec_is_subset_of(state.exec_mask_id, e0)
                        {
                            meta.local_vcc_branches.insert(*header);
                            if state.exec_known_nz && e0 == state.exec_mask_id {
                                BranchKind::Uniform
                            } else {
                                BranchKind::ExecZero {
                                    then_is_zero: false,
                                    is_vcc_pred: true,
                                    mask_pair: None,
                                }
                            }
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                };

                let mut lc = loop_ctx;
                match kind {
                    BranchKind::Uniform => {
                        let mut t_st = state.clone();
                        let mut t_w = WriteLog::default();
                        let t_end = self.step_region(
                            then_body,
                            &mut t_st,
                            tracker,
                            &mut t_w,
                            meta,
                            guard_depth,
                            can_break_diverged,
                            lc.as_deref_mut(),
                        )?;
                        let (e_st, e_w, e_end) = if let Some(eb) = else_body {
                            let mut st = state.clone();
                            let mut w = WriteLog::default();
                            let end = self.step_region(
                                eb,
                                &mut st,
                                tracker,
                                &mut w,
                                meta,
                                guard_depth,
                                can_break_diverged,
                                lc.as_deref_mut(),
                            )?;
                            (st, w, end)
                        } else {
                            (state.clone(), WriteLog::default(), false)
                        };
                        writes.merge_from(&t_w);
                        writes.merge_from(&e_w);
                        match (t_end, e_end) {
                            (true, true) => Some(true),
                            (false, true) => {
                                *state = t_st;
                                Some(false)
                            }
                            (true, false) => {
                                *state = e_st;
                                Some(false)
                            }
                            (false, false) => {
                                let fallback_eid = tracker.fresh();
                                *state = t_st.join(&e_st, fallback_eid);
                                Some(false)
                            }
                        }
                    }
                    BranchKind::ExecZero {
                        then_is_zero,
                        is_vcc_pred,
                        mask_pair,
                    } => {
                        state.ensure_val_ids(tracker);
                        if mask_pair.is_none()
                            && !is_vcc_pred
                            && let Some(else_r) = else_body.as_deref()
                            && self.try_step_tail_dup_execz_if(
                                then_is_zero,
                                then_body,
                                else_r,
                                state,
                                tracker,
                                writes,
                                meta,
                                guard_depth,
                            )
                        {
                            return Some(false);
                        }
                        if let Some((_, inst_off)) = mask_pair {
                            meta.scc64.insert(inst_off);
                        }
                        let d_next = guard_depth + 1;
                        let exec_nz_on_nz_arm = !is_vcc_pred
                            || (matches!(*cond_op, "s_cbranch_vccz" | "s_cbranch_vccnz")
                                && matches!(
                                    state.sgpr[106],
                                    HalfTaint::UniformPredMask(e0) if e0 != 0 && e0 == state.exec_mask_id
                                ))
                            || (matches!(*cond_op, "s_cbranch_scc0" | "s_cbranch_scc1")
                                && matches!(
                                    state.scc,
                                    SccTaint::UniformPredNz(e0) if e0 != 0 && e0 == state.exec_mask_id
                                ));
                        let prepare_arm = |st: &mut HalfState, is_nz: bool| {
                            if let Some((r, _)) = mask_pair {
                                let r = usize::from(r);
                                // Only advance `z_depth` to `d_next` if already `>= guard_depth`,
                                // preserving the invariant that `z_depth >= d` implies zero on
                                // every enclosing diverged guard `1..=d`.
                                if st.z_depth[r].min(st.z_depth[r + 1]) >= guard_depth {
                                    let (v0, v1) = (st.val_id[r], st.val_id[r + 1]);
                                    st.z_depth[r] = st.z_depth[r].max(d_next);
                                    st.z_depth[r + 1] = st.z_depth[r + 1].max(d_next);
                                    if v0 != 0 && v1 != 0 {
                                        if st.val_id[126] == v0
                                            && st.val_id[127] == v1
                                            && st.z_depth[126].min(st.z_depth[127]) >= guard_depth
                                        {
                                            st.z_depth[126] = st.z_depth[126].max(d_next);
                                            st.z_depth[127] = st.z_depth[127].max(d_next);
                                        }
                                        for c in 0..125 {
                                            if st.val_id[c] == v0
                                                && st.val_id[c + 1] == v1
                                                && st.z_depth[c].min(st.z_depth[c + 1])
                                                    >= guard_depth
                                            {
                                                st.z_depth[c] = st.z_depth[c].max(d_next);
                                                st.z_depth[c + 1] = st.z_depth[c + 1].max(d_next);
                                            }
                                        }
                                    }
                                }
                                let (v0, v1) = (st.val_id[r], st.val_id[r + 1]);
                                if is_nz {
                                    st.known_nz[r] = true;
                                    st.known_nz[r + 1] = true;
                                    if v0 != 0 && v1 != 0 {
                                        if st.val_id[126] == v0 && st.val_id[127] == v1 {
                                            st.exec_known_nz = true;
                                            st.known_nz[126] = true;
                                            st.known_nz[127] = true;
                                        }
                                        for c in 0..125 {
                                            if st.val_id[c] == v0 && st.val_id[c + 1] == v1 {
                                                st.known_nz[c] = true;
                                                st.known_nz[c + 1] = true;
                                            }
                                        }
                                    }
                                } else {
                                    st.known_nz[r] = false;
                                    st.known_nz[r + 1] = false;
                                    if v0 != 0
                                        && v1 != 0
                                        && st.val_id[126] == v0
                                        && st.val_id[127] == v1
                                    {
                                        st.exec_known_nz = false;
                                        st.known_nz[126] = false;
                                        st.known_nz[127] = false;
                                    }
                                }
                            } else {
                                if st.z_depth[126].min(st.z_depth[127]) >= guard_depth {
                                    let (v0, v1) = (st.val_id[126], st.val_id[127]);
                                    st.z_depth[126] = st.z_depth[126].max(d_next);
                                    st.z_depth[127] = st.z_depth[127].max(d_next);
                                    if v0 != 0 && v1 != 0 {
                                        for c in 0..125 {
                                            if st.val_id[c] == v0
                                                && st.val_id[c + 1] == v1
                                                && st.z_depth[c].min(st.z_depth[c + 1])
                                                    >= guard_depth
                                            {
                                                st.z_depth[c] = st.z_depth[c].max(d_next);
                                                st.z_depth[c + 1] = st.z_depth[c + 1].max(d_next);
                                            }
                                        }
                                    }
                                }
                                let nz = is_nz && exec_nz_on_nz_arm;
                                if nz {
                                    st.exec_known_nz = true;
                                    st.known_nz[126] = true;
                                    st.known_nz[127] = true;
                                    if st.val_id[126] != 0 && st.val_id[127] != 0 {
                                        let (v0, v1) = (st.val_id[126], st.val_id[127]);
                                        for c in 0..125 {
                                            if st.val_id[c] == v0 && st.val_id[c + 1] == v1 {
                                                st.known_nz[c] = true;
                                                st.known_nz[c + 1] = true;
                                            }
                                        }
                                    }
                                } else if !is_nz {
                                    st.exec_known_nz = false;
                                    st.known_nz[126] = false;
                                    st.known_nz[127] = false;
                                }
                            }
                        };

                        let brk_before = lc.as_ref().map_or(0, |l| l.break_states.len());
                        let cont_before = lc.as_ref().map_or(0, |l| l.cont_states.len());

                        let mut t_st = state.clone();
                        let mut e_st = state.clone();
                        prepare_arm(&mut t_st, !then_is_zero);
                        prepare_arm(&mut e_st, then_is_zero);

                        let mut t_w = WriteLog::default();
                        let mut e_w = WriteLog::default();
                        let (t_end, e_end, t_had_div, e_had_div) = if then_is_zero {
                            let te = self.step_region(
                                then_body,
                                &mut t_st,
                                tracker,
                                &mut t_w,
                                meta,
                                d_next,
                                true,
                                lc.as_deref_mut(),
                            )?;
                            let t_brk_after = lc.as_ref().map_or(0, |l| l.break_states.len());
                            let t_cnt_after = lc.as_ref().map_or(0, |l| l.cont_states.len());
                            let t_div = lc.as_ref().is_some_and(|l| {
                                d_next > l.entry_guard_depth
                                    && (t_brk_after > brk_before || t_cnt_after > cont_before)
                            });
                            let zero_always_breaks = te
                                && lc.as_ref().is_none_or(|l| l.cont_states.len() == cont_before);
                            let ee = if let Some(eb) = else_body {
                                self.step_region(
                                    eb,
                                    &mut e_st,
                                    tracker,
                                    &mut e_w,
                                    meta,
                                    d_next,
                                    can_break_diverged && zero_always_breaks,
                                    lc.as_deref_mut(),
                                )?
                            } else {
                                false
                            };
                            let e_div = lc.as_ref().is_some_and(|l| {
                                d_next > l.entry_guard_depth
                                    && (l.break_states.len() > t_brk_after
                                        || l.cont_states.len() > t_cnt_after)
                            });
                            (te, ee, t_div, e_div)
                        } else {
                            let ee = if let Some(eb) = else_body {
                                self.step_region(
                                    eb,
                                    &mut e_st,
                                    tracker,
                                    &mut e_w,
                                    meta,
                                    d_next,
                                    true,
                                    lc.as_deref_mut(),
                                )?
                            } else {
                                false
                            };
                            let e_brk_after = lc.as_ref().map_or(0, |l| l.break_states.len());
                            let e_cnt_after = lc.as_ref().map_or(0, |l| l.cont_states.len());
                            let e_div = lc.as_ref().is_some_and(|l| {
                                d_next > l.entry_guard_depth
                                    && (e_brk_after > brk_before || e_cnt_after > cont_before)
                            });
                            let zero_always_breaks = ee
                                && lc.as_ref().is_none_or(|l| l.cont_states.len() == cont_before);
                            let te = self.step_region(
                                then_body,
                                &mut t_st,
                                tracker,
                                &mut t_w,
                                meta,
                                d_next,
                                can_break_diverged && zero_always_breaks,
                                lc.as_deref_mut(),
                            )?;
                            let t_div = lc.as_ref().is_some_and(|l| {
                                d_next > l.entry_guard_depth
                                    && (l.break_states.len() > e_brk_after
                                        || l.cont_states.len() > e_cnt_after)
                            });
                            (te, ee, t_div, e_div)
                        };
                        let had_diverged_exit = t_had_div || e_had_div;
                        if had_diverged_exit && let Some(l) = lc.as_deref_mut() {
                            let reg = mask_pair.map_or(126u8, |(r, _)| r);
                            if !l.zero_mask_regs.contains(&reg) {
                                l.zero_mask_regs.push(reg);
                            }
                        }
                        writes.merge_from(&t_w);
                        writes.merge_from(&e_w);

                        match (t_end, e_end) {
                            (true, true) => {
                                if lc.is_none() && (mask_pair.is_some() || is_vcc_pred) {
                                    return None;
                                }
                                Some(true)
                            }
                            (false, true) => {
                                if lc.is_none() {
                                    // Early shader return on `else` arm: only sound when `else` is
                                    // strictly the `EXEC == 0` arm; keep `d_next` alive via
                                    // `exit_exec_depth` so `EXEC` stays 0 on the exited half.
                                    if mask_pair.is_some() || is_vcc_pred || then_is_zero {
                                        return None;
                                    }
                                    t_st.exit_exec_depth = t_st.exit_exec_depth.max(d_next);
                                    *state = t_st;
                                    return Some(false);
                                }
                                let mut preserved_loop_mask: Option<(usize, u32)> = None;
                                if let Some(l) = lc
                                    && d_next > l.entry_guard_depth
                                    && l.diverged_exit
                                {
                                    if !then_is_zero
                                        && let Some((r, _)) = mask_pair
                                    {
                                        let rc = usize::from(r);
                                        if t_st.z_depth[rc].min(t_st.z_depth[rc + 1])
                                            >= l.entry_guard_depth
                                        {
                                            preserved_loop_mask = Some((rc, l.entry_guard_depth));
                                        }
                                    }
                                    for r in (0..=126usize).step_by(2) {
                                        let zd = t_st.z_depth[r].min(t_st.z_depth[r + 1]);
                                        if zd >= d_next && zd != u32::MAX {
                                            let r8 = r as u8;
                                            if !l.zero_mask_regs.contains(&r8) {
                                                l.zero_mask_regs.push(r8);
                                            }
                                        }
                                    }
                                }
                                t_st.collapse_diverged_depth(d_next, guard_depth);
                                if let Some((rc, _)) = preserved_loop_mask {
                                    t_st.z_depth[rc] = t_st.z_depth[rc].max(guard_depth);
                                    t_st.z_depth[rc + 1] = t_st.z_depth[rc + 1].max(guard_depth);
                                }
                                *state = t_st;
                                Some(false)
                            }
                            (true, false) => {
                                if lc.is_none() {
                                    // Early shader return on `then` arm: only sound when `then` is
                                    // strictly the `EXEC == 0` arm; keep `d_next` alive via
                                    // `exit_exec_depth` so `EXEC` stays 0 on the exited half.
                                    if mask_pair.is_some() || is_vcc_pred || !then_is_zero {
                                        return None;
                                    }
                                    e_st.exit_exec_depth = e_st.exit_exec_depth.max(d_next);
                                    *state = e_st;
                                    return Some(false);
                                }
                                let mut preserved_loop_mask: Option<(usize, u32)> = None;
                                if let Some(l) = lc
                                    && d_next > l.entry_guard_depth
                                    && l.diverged_exit
                                {
                                    if then_is_zero
                                        && let Some((r, _)) = mask_pair
                                    {
                                        let rc = usize::from(r);
                                        if e_st.z_depth[rc].min(e_st.z_depth[rc + 1])
                                            >= l.entry_guard_depth
                                        {
                                            preserved_loop_mask = Some((rc, l.entry_guard_depth));
                                        }
                                    }
                                    for r in (0..=126usize).step_by(2) {
                                        let zd = e_st.z_depth[r].min(e_st.z_depth[r + 1]);
                                        if zd >= d_next && zd != u32::MAX {
                                            let r8 = r as u8;
                                            if !l.zero_mask_regs.contains(&r8) {
                                                l.zero_mask_regs.push(r8);
                                            }
                                        }
                                    }
                                }
                                e_st.collapse_diverged_depth(d_next, guard_depth);
                                if let Some((rc, _)) = preserved_loop_mask {
                                    e_st.z_depth[rc] = e_st.z_depth[rc].max(guard_depth);
                                    e_st.z_depth[rc + 1] = e_st.z_depth[rc + 1].max(guard_depth);
                                }
                                *state = e_st;
                                Some(false)
                            }
                            (false, false) => {
                                let exec_same_val = t_st.val_id[126] != 0
                                    && t_st.val_id[126] == e_st.val_id[126]
                                    && t_st.val_id[127] != 0
                                    && t_st.val_id[127] == e_st.val_id[127];
                                let exec_zero_guarded = t_st.sgpr[126].is_exact_mask()
                                    && t_st.sgpr[127].is_exact_mask()
                                    && e_st.sgpr[126].is_exact_mask()
                                    && e_st.sgpr[127].is_exact_mask()
                                    && t_st.z_depth[126].min(t_st.z_depth[127]) >= d_next
                                    && e_st.z_depth[126].min(e_st.z_depth[127]) >= d_next;
                                if had_diverged_exit {
                                    if let Some(l) = lc {
                                        for r in (0..=126usize).step_by(2) {
                                            let zd = t_st.z_depth[r]
                                                .min(t_st.z_depth[r + 1])
                                                .min(e_st.z_depth[r].min(e_st.z_depth[r + 1]));
                                            if zd >= d_next && zd != u32::MAX {
                                                let r8 = r as u8;
                                                if !l.zero_mask_regs.contains(&r8) {
                                                    l.zero_mask_regs.push(r8);
                                                }
                                            }
                                        }
                                    }
                                    if t_had_div {
                                        t_st.collapse_diverged_depth(d_next, guard_depth);
                                    }
                                    if e_had_div {
                                        e_st.collapse_diverged_depth(d_next, guard_depth);
                                    }
                                }
                                let mut merged = state.clone();
                                if had_diverged_exit {
                                    for c in 0..126 {
                                        merged.z_depth[c] =
                                            t_st.z_depth[c].min(e_st.z_depth[c]).min(guard_depth);
                                    }
                                    for (_, _, z, _) in merged.lanes.values_mut() {
                                        if *z != u32::MAX {
                                            *z = 0;
                                        }
                                    }
                                }
                                if exec_same_val {
                                    let et = t_st.sgpr[126]
                                        .join(e_st.sgpr[126])
                                        .join(t_st.sgpr[127])
                                        .join(e_st.sgpr[127]);
                                    merged.sgpr[126] = et;
                                    merged.sgpr[127] = et;
                                    merged.z_depth[126] =
                                        t_st.z_depth[126].min(e_st.z_depth[126]).min(guard_depth);
                                    merged.z_depth[127] =
                                        t_st.z_depth[127].min(e_st.z_depth[127]).min(guard_depth);
                                    merged.val_id[126] = t_st.val_id[126];
                                    merged.val_id[127] = t_st.val_id[127];
                                    merged.exec_mask_id = t_st.exec_mask_id;
                                    let same_as_entry = t_st.val_id[126] == state.val_id[126]
                                        && t_st.val_id[127] == state.val_id[127];
                                    merged.exec_known_nz = (t_st.exec_known_nz && e_st.exec_known_nz)
                                        || (same_as_entry && state.exec_known_nz);
                                    merged.known_nz[126] = merged.exec_known_nz;
                                    merged.known_nz[127] = merged.exec_known_nz;
                                } else if exec_zero_guarded {
                                    merged.sgpr[126] = HalfTaint::Mask;
                                    merged.sgpr[127] = HalfTaint::Mask;
                                    merged.z_depth[126] =
                                        t_st.z_depth[126].min(e_st.z_depth[126]).min(guard_depth);
                                    merged.z_depth[127] =
                                        t_st.z_depth[127].min(e_st.z_depth[127]).min(guard_depth);
                                    merged.val_id[126] = 0;
                                    merged.val_id[127] = 0;
                                    merged.exec_mask_id = tracker.fresh();
                                    merged.exec_known_nz = false;
                                    merged.known_nz[126] = false;
                                    merged.known_nz[127] = false;
                                    merged.const_val[126] = None;
                                    merged.const_val[127] = None;
                                } else {
                                    merged.sgpr[126] = HalfTaint::Divergent;
                                    merged.sgpr[127] = HalfTaint::Divergent;
                                    merged.z_depth[126] = 0;
                                    merged.z_depth[127] = 0;
                                    merged.val_id[126] = 0;
                                    merged.val_id[127] = 0;
                                    merged.exec_mask_id = 0;
                                    merged.exec_known_nz = false;
                                    merged.known_nz[126] = false;
                                    merged.known_nz[127] = false;
                                    merged.const_val[126] = None;
                                    merged.const_val[127] = None;
                                }
                                merged.exec_gen = if t_w.sgpr[126]
                                    || t_w.sgpr[127]
                                    || e_w.sgpr[126]
                                    || e_w.sgpr[127]
                                {
                                    tracker.fresh()
                                } else {
                                    state.exec_gen
                                };
                                for r in 0..256 {
                                    if t_w.vgpr[r]
                                        || e_w.vgpr[r]
                                        || t_st.vgpr_u_exec[r] != e_st.vgpr_u_exec[r]
                                    {
                                        merged.vgpr_u_exec[r] = 0;
                                    }
                                }

                                let zero_is_empty = if then_is_zero {
                                    region_is_empty(then_body)
                                } else {
                                    else_body.as_deref().is_none_or(region_is_empty)
                                };
                                let (nz_st, nz_w, zero_w) = if then_is_zero {
                                    (&e_st, &e_w, &t_w)
                                } else {
                                    (&t_st, &t_w, &e_w)
                                };

                                for c in 0..126 {
                                    if !(t_w.sgpr[c] || e_w.sgpr[c]) {
                                        continue;
                                    }
                                    if t_st.val_id[c] != 0
                                        && t_st.val_id[c] == e_st.val_id[c]
                                        && t_st.parity[c] == e_st.parity[c]
                                    {
                                        merged.sgpr[c] = t_st.sgpr[c].join(e_st.sgpr[c]);
                                        merged.parity[c] = t_st.parity[c];
                                        merged.z_depth[c] = t_st.z_depth[c]
                                            .min(e_st.z_depth[c])
                                            .min(guard_depth);
                                        merged.val_id[c] = t_st.val_id[c];
                                        merged.uniform_bool_mask[c] =
                                            t_st.uniform_bool_mask[c] && e_st.uniform_bool_mask[c];
                                        merged.known_nz[c] = (t_st.known_nz[c] && e_st.known_nz[c])
                                            || (state.known_nz[c]
                                                && t_st.val_id[c] == state.val_id[c]);
                                        merged.const_val[c] = if t_st.const_val[c] == e_st.const_val[c] {
                                            t_st.const_val[c]
                                        } else {
                                            None
                                        };
                                        merged.bool01[c] = t_st.bool01[c] && e_st.bool01[c];
                                    } else if t_st.const_val[c].is_some()
                                        && t_st.const_val[c] == e_st.const_val[c]
                                    {
                                        let cv = t_st.const_val[c].unwrap();
                                        merged.sgpr[c] = HalfTaint::Uniform;
                                        merged.parity[c] = (c & 1) as u8;
                                        merged.z_depth[c] = if cv == 0 { u32::MAX } else { 0 };
                                        merged.val_id[c] = tracker.fresh();
                                        merged.uniform_bool_mask[c] = false;
                                        merged.known_nz[c] = false;
                                        merged.const_val[c] = Some(cv);
                                        merged.bool01[c] = matches!(cv, 0 | 1);
                                    } else if !is_vcc_pred
                                        && zero_is_empty
                                        && !zero_w.sgpr[c]
                                        && nz_w.sgpr[c]
                                        && nz_st.sgpr[c].join(state.sgpr[c]) != HalfTaint::Divergent
                                        && (nz_st.sgpr[c].is_exact_mask()
                                            || matches!(nz_st.sgpr[c], HalfTaint::MaskIfExec(_)))
                                        && (state.sgpr[c].is_exact_mask()
                                            || matches!(state.sgpr[c], HalfTaint::MaskIfExec(_)))
                                        && nz_st.parity[c] == (c & 1) as u8
                                        && state.parity[c] == (c & 1) as u8
                                        && state.val_id[c] != 0
                                        && {
                                            let b_vid = match mask_pair {
                                                Some((r, _)) => state.val_id[usize::from(r)],
                                                None => state.val_id[126],
                                            };
                                            b_vid != 0
                                                && nz_st.eq_when_zero[c] == (b_vid, state.val_id[c])
                                        }
                                    {
                                        // Updated on `mask != 0` via ops that are identity when
                                        // `mask == 0` (e.g. `s_andn2_b64` + `s_or_b64` with `v_cmp`):
                                        // exact across all active lanes on both arms!
                                        let jt = nz_st.sgpr[c].join(state.sgpr[c]);
                                        merged.sgpr[c] = if jt == HalfTaint::Uniform {
                                            HalfTaint::Mask
                                        } else {
                                            jt
                                        };
                                        merged.parity[c] = (c & 1) as u8;
                                        merged.z_depth[c] = nz_st.z_depth[c]
                                            .min(state.z_depth[c])
                                            .min(guard_depth);
                                        merged.val_id[c] = 0;
                                        merged.uniform_bool_mask[c] = false;
                                        merged.known_nz[c] = false;
                                        merged.const_val[c] = None;
                                        merged.bool01[c] = false;
                                        merged.eq_when_zero[c] = (0, 0);
                                        merged.zero_when_zero[c] = 0;
                                    } else if mask_pair.is_none()
                                        && !is_vcc_pred
                                        && zero_is_empty
                                        && !zero_w.sgpr[c]
                                        && nz_w.sgpr[c]
                                        && nz_st.sgpr[c].is_exact_mask()
                                        && nz_st.parity[c] == (c & 1) as u8
                                        && merged.sgpr[126].is_exact_mask()
                                        && merged.exec_mask_id != 0
                                    {
                                        // Computed inside `if (my_exec != 0)` only; exact on every
                                        // 1-bit of `EXEC` and sanitizable by `s_and_b64`/`s_orn2_b64` with `EXEC`.
                                        merged.sgpr[c] = HalfTaint::MaskIfExec(merged.exec_mask_id);
                                        merged.parity[c] = (c & 1) as u8;
                                        merged.z_depth[c] = 0;
                                        merged.val_id[c] = 0;
                                        merged.uniform_bool_mask[c] = false;
                                        merged.known_nz[c] = false;
                                        merged.const_val[c] = None;
                                    } else {
                                        merged.sgpr[c] = HalfTaint::Divergent;
                                        merged.parity[c] = (c & 1) as u8;
                                        merged.z_depth[c] = 0;
                                        merged.val_id[c] = 0;
                                        merged.uniform_bool_mask[c] = false;
                                        merged.known_nz[c] = false;
                                        merged.const_val[c] = None;
                                        merged.bool01[c] = false;
                                    }
                                }
                                if t_w.scc || e_w.scc {
                                    merged.scc = SccTaint::Divergent;
                                    merged.scc_bool_vid = 0;
                                } else if let SccTaint::MaskPairNz { reg, .. } = merged.scc {
                                    let r = usize::from(reg);
                                    if t_w.sgpr[r]
                                        || t_w.sgpr[r + 1]
                                        || e_w.sgpr[r]
                                        || e_w.sgpr[r + 1]
                                    {
                                        merged.scc = SccTaint::Divergent;
                                    }
                                }
                                for &key in t_w.lanes.iter().chain(e_w.lanes.iter()) {
                                    match (t_st.lanes.get(&key), e_st.lanes.get(&key)) {
                                        (
                                            Some(&(t1, p1, z1, v1)),
                                            Some(&(t2, p2, z2, v2)),
                                        ) if v1 != 0 && v1 == v2 && p1 == p2 => {
                                            merged.lanes.insert(
                                                key,
                                                (t1.join(t2), p1, z1.min(z2).min(guard_depth), v1),
                                            );
                                        }
                                        _ => {
                                            merged
                                                .lanes
                                                .insert(key, (HalfTaint::Divergent, 0, 0, 0));
                                        }
                                    }
                                }
                                *state = merged;
                                Some(false)
                            }
                        }
                    }
                }
            }
            Region::Loop(body) => {
                if self.try_waterfall_loop(body, state, tracker, writes, meta, guard_depth) {
                    return Some(false);
                }

                state.ensure_val_ids(tracker);
                let pre_loop_id = tracker.next_id;
                let mut d_loop = guard_depth;
                let mut diverged = false;
                let mut seed_zero_regs: Vec<u8> = Vec::new();
                let mut pass_attempts = 0u32;
                let final_res = loop {
                    if pass_attempts >= 8 {
                        break None;
                    }
                    pass_attempts += 1;
                    let mut hdr = state.clone();
                    if diverged {
                        if seed_zero_regs.is_empty() {
                            break None;
                        }
                        seed_zero_regs.retain(|&r| {
                            let rc = usize::from(r);
                            hdr.z_depth[rc].min(hdr.z_depth[rc + 1]) >= guard_depth
                        });
                        if seed_zero_regs.is_empty() {
                            break None;
                        }
                        for &r in &seed_zero_regs {
                            let rc = usize::from(r);
                            hdr.z_depth[rc] = hdr.z_depth[rc].max(d_loop);
                            hdr.z_depth[rc + 1] = hdr.z_depth[rc + 1].max(d_loop);
                            hdr.known_nz[rc] = false;
                            hdr.known_nz[rc + 1] = false;
                            if rc == 126 {
                                hdr.exec_known_nz = false;
                            }
                        }
                    }
                    let hdr_fallback_eid = tracker.fresh();
                    let mut converged = None;
                    let mut retry_with: Option<Vec<u8>> = None;
                    for _ in 0..16 {
                        let mut iter_st = hdr.clone();
                        let mut iter_meta = LocalHalfMeta::default();
                        let mut lc = LoopRunCtx {
                            entry_guard_depth: d_loop,
                            diverged_exit: diverged,
                            zero_mask_regs: Vec::new(),
                            break_states: Vec::new(),
                            exit_states: HashMap::new(),
                            cont_states: Vec::new(),
                            writes: WriteLog::default(),
                        };
                        let mut body_w = WriteLog::default();
                        let ended = self.step_region(
                            body,
                            &mut iter_st,
                            tracker,
                            &mut body_w,
                            &mut iter_meta,
                            d_loop,
                            true,
                            Some(&mut lc),
                        )?;
                        lc.writes.merge_from(&body_w);
                        if !ended {
                            lc.cont_states.push(iter_st);
                        }
                        if lc.diverged_exit && !diverged {
                            diverged = true;
                            d_loop = guard_depth + 1;
                            let mut next_seed = lc.zero_mask_regs;
                            if !next_seed.contains(&126) {
                                next_seed.push(126);
                            }
                            retry_with = Some(next_seed);
                            break;
                        }
                        let mut next_hdr = hdr.clone();
                        for cs in &lc.cont_states {
                            next_hdr = next_hdr.join(cs, hdr_fallback_eid);
                        }
                        if diverged {
                            let survived: Vec<u8> = seed_zero_regs
                                .iter()
                                .copied()
                                .filter(|&r| {
                                    let rc = usize::from(r);
                                    next_hdr.z_depth[rc].min(next_hdr.z_depth[rc + 1]) >= d_loop
                                })
                                .collect();
                            if survived.len() < seed_zero_regs.len() {
                                if !survived.is_empty() {
                                    retry_with = Some(survived);
                                }
                                break;
                            }
                        }
                        if next_hdr == hdr {
                            converged = Some((lc, iter_meta));
                            break;
                        }
                        hdr = next_hdr;
                    }
                    if let Some(res) = converged {
                        break Some(res);
                    }
                    if let Some(next_seed) = retry_with {
                        seed_zero_regs = next_seed;
                        continue;
                    }
                    break None;
                };
                let (lc, loop_meta) = final_res?;
                if lc.break_states.is_empty() {
                    return None;
                }
                meta.scc64.extend(loop_meta.scc64);
                meta.guarded_waterfalls.extend(loop_meta.guarded_waterfalls);
                meta.local_vcc_branches.extend(loop_meta.local_vcc_branches);
                writes.merge_from(&lc.writes);
                if diverged {
                    let mut out = state.clone();
                    for c in 0..126 {
                        if lc.writes.sgpr[c] {
                            let restored_to_entry = state.val_id[c] != 0
                                && lc.break_states.iter().all(|bs| {
                                    bs.val_id[c] == state.val_id[c]
                                        && bs.parity[c] == state.parity[c]
                                })
                                && lc.cont_states.iter().all(|cs| {
                                    cs.val_id[c] == state.val_id[c]
                                        && cs.parity[c] == state.parity[c]
                                });
                            let restored_pre_loop_exact = {
                                let vid = lc.break_states[0].val_id[c];
                                let par = lc.break_states[0].parity[c];
                                vid != 0
                                    && vid < pre_loop_id
                                    && lc.break_states.iter().all(|bs| {
                                        bs.val_id[c] == vid
                                            && bs.parity[c] == par
                                            && bs.sgpr[c].is_exact_mask()
                                    })
                            };
                            if restored_to_entry {
                                // Clobbered as a temp and restored to its exact loop-entry value
                                // on every break and continuation path; keep entry state intact.
                            } else if restored_pre_loop_exact {
                                out.sgpr[c] = lc
                                    .break_states
                                    .iter()
                                    .skip(1)
                                    .fold(lc.break_states[0].sgpr[c], |acc, bs| {
                                        acc.join(bs.sgpr[c])
                                    });
                                out.parity[c] = lc.break_states[0].parity[c];
                                out.z_depth[c] = lc
                                    .break_states
                                    .iter()
                                    .map(|bs| bs.z_depth[c])
                                    .min()
                                    .unwrap_or(0)
                                    .min(guard_depth);
                                out.val_id[c] = lc.break_states[0].val_id[c];
                                out.uniform_bool_mask[c] =
                                    lc.break_states.iter().all(|bs| bs.uniform_bool_mask[c]);
                                out.known_nz[c] = lc.break_states.iter().all(|bs| bs.known_nz[c]);
                                out.const_val[c] = if lc
                                    .break_states
                                    .iter()
                                    .all(|bs| bs.const_val[c] == lc.break_states[0].const_val[c])
                                {
                                    lc.break_states[0].const_val[c]
                                } else {
                                    None
                                };
                            } else if let Some(cv) = lc.break_states[0].const_val[c]
                                && lc.break_states.iter().all(|bs| bs.const_val[c] == Some(cv))
                            {
                                out.sgpr[c] = HalfTaint::Uniform;
                                out.parity[c] = (c & 1) as u8;
                                out.z_depth[c] = if cv == 0 { u32::MAX } else { 0 };
                                out.val_id[c] = tracker.fresh();
                                out.uniform_bool_mask[c] = false;
                                out.known_nz[c] = false;
                                out.const_val[c] = Some(cv);
                            } else {
                                out.sgpr[c] = HalfTaint::Divergent;
                                out.parity[c] = (c & 1) as u8;
                                out.z_depth[c] = 0;
                                out.val_id[c] = 0;
                                out.uniform_bool_mask[c] = false;
                                out.known_nz[c] = false;
                                out.const_val[c] = None;
                            }
                        }
                    }
                    if lc.writes.scc {
                        out.scc = SccTaint::Divergent;
                    } else if let SccTaint::MaskPairNz { reg, .. } = out.scc {
                        let r = usize::from(reg);
                        if lc.writes.sgpr[r] || lc.writes.sgpr[r + 1] {
                            out.scc = SccTaint::Divergent;
                        }
                    }
                    for &key in &lc.writes.lanes {
                        out.lanes.insert(key, (HalfTaint::Divergent, 0, 0, 0));
                    }
                    let exec_exact_on_exit = lc.break_states.iter().all(|bs| {
                        bs.sgpr[126].is_exact_mask()
                            && bs.sgpr[127].is_exact_mask()
                            && bs.z_depth[126].min(bs.z_depth[127]) >= d_loop
                    }) && lc.cont_states.iter().all(|cs| {
                        cs.sgpr[126].is_exact_mask()
                            && cs.sgpr[127].is_exact_mask()
                            && cs.z_depth[126].min(cs.z_depth[127]) >= d_loop
                    });
                    if !lc.writes.sgpr[126] && !lc.writes.sgpr[127] {
                    } else if exec_exact_on_exit {
                        out.sgpr[126] = HalfTaint::Mask;
                        out.sgpr[127] = HalfTaint::Mask;
                        out.z_depth[126] = guard_depth;
                        out.z_depth[127] = guard_depth;
                        out.val_id[126] = 0;
                        out.val_id[127] = 0;
                        out.uniform_bool_mask[126] = false;
                        out.uniform_bool_mask[127] = false;
                        out.known_nz[126] = false;
                        out.known_nz[127] = false;
                        out.const_val[126] = None;
                        out.const_val[127] = None;
                        out.exec_gen = tracker.fresh();
                        out.exec_mask_id = tracker.fresh();
                        out.exec_known_nz = false;
                    } else {
                        out.sgpr[126] = HalfTaint::Divergent;
                        out.sgpr[127] = HalfTaint::Divergent;
                        out.z_depth[126] = 0;
                        out.z_depth[127] = 0;
                        out.val_id[126] = 0;
                        out.val_id[127] = 0;
                        out.uniform_bool_mask[126] = false;
                        out.uniform_bool_mask[127] = false;
                        out.known_nz[126] = false;
                        out.known_nz[127] = false;
                        out.const_val[126] = None;
                        out.const_val[127] = None;
                        out.exec_gen = tracker.fresh();
                        out.exec_mask_id = 0;
                        out.exec_known_nz = false;
                    }
                    for r in 0..256 {
                        if lc.writes.vgpr[r] {
                            out.vgpr_u_exec[r] = 0;
                        }
                    }
                    *state = out;
                } else {
                    let exit_fallback_eid = tracker.fresh();
                    let mut joined = lc.break_states[0].clone();
                    for bs in &lc.break_states[1..] {
                        joined = joined.join(bs, exit_fallback_eid);
                    }
                    joined.clamp_z_depth(guard_depth);
                    *state = joined;
                }
                if !lc.exit_states.is_empty() {
                    let mut exit_map = HashMap::new();
                    for (k, states) in lc.exit_states {
                        let eid = tracker.fresh();
                        let mut j = states[0].clone();
                        for s in &states[1..] {
                            j = j.join(s, eid);
                        }
                        exit_map.insert(k, j);
                    }
                    state.pending_dispatch = Some((d_loop, diverged, exit_map));
                }
                Some(false)
            }
        }
    }

    /// Finds the longest prefix `items[..best_end]` (with `best_end >= 1` and at least one
    /// non-local yield) that can execute independently per 32-lane half-warp with zero
    /// cross-half barriers and provably identical Wave64 results at exit.
    fn find_local_half_prefix(
        &self,
        items: &[Region],
        block_yields: &[bool],
        cont_live: Option<(&[bool; 128], bool, &[bool])>,
    ) -> Option<(usize, LocalHalfMeta)> {
        if items.is_empty() {
            return None;
        }
        let exec_known_nz = region_entry_block(&items[0])
            .and_then(|b| self.exec_in.get(b))
            .is_some_and(|st| st.exec == super::execflow::ALL);
        let mut state = HalfState::entry(exec_known_nz);
        let mut tracker = HalfTracker::new();
        let mut writes = WriteLog::default();
        let mut meta = LocalHalfMeta::default();
        let mut seen_yield = false;
        let mut best: Option<(usize, LocalHalfMeta)> = None;

        for (idx, item) in items.iter().enumerate() {
            if !region_has_no_exits(item, 0) {
                break;
            }
            let Some(false) = self.step_region(
                item,
                &mut state,
                &mut tracker,
                &mut writes,
                &mut meta,
                0,
                false,
                None,
            ) else {
                break;
            };
            if region_has_yield(item, block_yields) {
                seen_yield = true;
            }
            if !seen_yield {
                continue;
            }
            let next_live = items[idx + 1..]
                .iter()
                .find(|r| !region_is_empty(r))
                .map_or(cont_live, |next_r| match next_r {
                    Region::Return => {
                        Some((&[false; 128] as &[bool; 128], false, self.no_lanes_live))
                    }
                    _ => region_entry_block(next_r).map(|b| {
                        (
                            &self.live_in[b],
                            self.scc_live_in[b],
                            self.lane_live_in[b].as_slice(),
                        )
                    }),
                });
            let (live_sgpr, live_scc, live_lanes) = match next_live {
                Some((s, sc, ll)) => (Some(s), sc, Some(ll)),
                None => (None, true, None),
            };
            if self.exit_reconverges(&state, live_sgpr, live_scc, live_lanes) {
                best = Some((idx + 1, meta.clone()));
            }
        }
        best
    }

    fn check_local_half_suffix_with_exits(
        &self,
        items: &[Region],
        block_yields: &[bool],
    ) -> Option<LocalHalfMeta> {
        if items.is_empty() {
            return None;
        }
        let env = CoopLocalEnv {
            allow_early_exit: true,
            ..*self
        };
        let exec_known_nz = region_entry_block(&items[0])
            .and_then(|b| env.exec_in.get(b))
            .is_some_and(|st| st.exec == super::execflow::ALL);
        let mut state = HalfState::entry(exec_known_nz);
        let mut tracker = HalfTracker::new();
        let mut writes = WriteLog::default();
        let mut meta = LocalHalfMeta::default();
        let mut seen_yield = false;

        for item in items {
            let eff_guard = state.exit_exec_depth;
            let ended = env.step_region(
                item,
                &mut state,
                &mut tracker,
                &mut writes,
                &mut meta,
                eff_guard,
                false,
                None,
            )?;
            if region_has_yield(item, block_yields) {
                seen_yield = true;
            }
            if ended {
                break;
            }
        }
        seen_yield.then_some(meta)
    }
}

#[derive(Debug)]
pub(crate) struct CoopState {
    pub pc_var: u32,
    pub state_var: u32,
    pub yield_var: u32,
    pub switch_merge: u32,
    pub next_pc: u32,
    pub cases: Vec<(u32, u32)>,
    pub tmp_vars: [u32; 4],
}

#[derive(Debug, Default)]
pub(crate) struct Wave64Vars {
    pub plan: Wave64Plan,
    pub coop: Option<CoopState>,
    pub uniform_readfirstlanes: HashSet<usize>,
    pub local_ballots: HashSet<usize>,
    ping_var: Option<u32>,
    epoch_var: Option<u32>,
    sync_var: Option<u32>,
    ballot_var: Option<u32>,
    scalar_var: Option<u32>,
    xfer_var: Option<u32>,
    deferred_rfl_var: Option<u32>,
    deferred_rfl_stride: u32,
}

impl Wave64Plan {
    pub fn analyze(
        cfg: &Cfg,
        opts: &ShaderOptions,
        wg: [u32; 3],
        has_harness: bool,
        lane_regs: &HashMap<u8, LaneReg>,
        rq_plan: &super::rayquery::Plan,
    ) -> Self {
        let total_threads = wg[0].max(1).saturating_mul(wg[1].max(1)).saturating_mul(wg[2].max(1));
        let num_warps = total_threads.div_ceil(32).clamp(1, 32);
        let stage_ok = has_harness
            || matches!(
                opts.stage,
                ShaderStage::Compute | ShaderStage::Mesh | ShaderStage::Amplification
            );
        let has_s_barrier = cfg
            .blocks
            .iter()
            .any(|b| b.insts.iter().any(|i| i.name() == Some("s_barrier")))
            || rq_plan
                .callback_insts()
                .any(|i| i.name() == Some("s_barrier"));
        let paired = opts.target.wave64 == Wave64::Paired;
        let is_paired_mesh_task = paired
            && matches!(opts.stage, ShaderStage::Mesh | ShaderStage::Amplification)
            && !has_harness
            && total_threads > 32;
        let is_paired_nonuniform_compute_bar = paired
            && opts.stage == ShaderStage::Compute
            && !has_harness
            && total_threads > 32
            && has_s_barrier
            && has_nonuniform_barrier(cfg);
        let active = paired && opts.wave64 && stage_ok && total_threads > 32;
        if !active && !(is_paired_mesh_task && has_s_barrier) && !is_paired_nonuniform_compute_bar {
            return Self::default();
        }
        let max_waves = total_threads.div_ceil(64).max(1);
        let tail = total_threads % 64;
        let always_has_partner = tail == 0 || tail > 32;

        let mut needs_ballot = active
            && ((opts.dispatch_threads && opts.stage == ShaderStage::Compute)
                || rq_plan.has_any_callback());
        let mut needs_scalar = false;
        let mut needs_xfer = false;
        let needs_lds_sync = active && compute_lds_hazards(cfg, true).0;
        let uniform_rfl = if active && !has_harness {
            compute_uniform_readfirstlanes(cfg, opts, rq_plan)
        } else {
            HashSet::new()
        };
        let local_ballots = if active && !has_harness {
            compute_local_ballots(cfg, lane_regs)
        } else {
            HashSet::new()
        };

        if active {
            for inst in cfg
                .blocks
                .iter()
                .flat_map(|b| b.insts.iter())
                .chain(rq_plan.callback_insts())
            {
                let Some(name) = inst.name() else {
                    continue;
                };
                if is_ballot_producer(name) {
                    let fields = inst.fields(true);
                    if !local_ballots.contains(&inst.offset)
                        && !is_scalar_uniform_vcmp(&fields, name)
                    {
                        needs_ballot = true;
                    }
                } else if (name == "v_readfirstlane_b32" && !uniform_rfl.contains(&inst.offset))
                    || matches!(name, "ds_append" | "ds_consume")
                {
                    needs_scalar = true;
                } else if name == "v_readlane_b32" {
                    let fields = inst.fields(true);
                    let is_pure = if let crate::gfx10::Fields::Valu(v) = fields {
                        if let crate::gfx10::Operand::Vector { reg, .. } = v.src[0]
                            && super::execflow::const_lane(&v.src[1], true).is_some()
                        {
                            lane_regs.get(&reg).is_some_and(|lr| lr.pure)
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !is_pure {
                        needs_xfer = true;
                    }
                }
            }
        }

        let coop_barrier = is_paired_nonuniform_compute_bar
            || (is_paired_mesh_task
                && (has_s_barrier
                    || (active && (needs_ballot || needs_scalar || needs_xfer || needs_lds_sync))));
        let needs_sync = active
            && !coop_barrier
            && max_waves > 1
            && (needs_ballot || needs_scalar || needs_xfer || needs_lds_sync);
        let base_lds_bytes = (if needs_ballot { max_waves * 4 * 4 } else { 0 })
            + (if needs_scalar { max_waves * 2 * 4 } else { 0 })
            + (if needs_xfer { max_waves * 128 * 4 } else { 0 })
            + (if needs_sync { max_waves * 4 } else { 0 })
            + (if coop_barrier { 6 * 4 } else { 0 });
        let vgpr_array_len = u32::from(cfg.max_vgpr.max(opts.vgprs).clamp(1, 256));
        let shared_vgpr_bytes = if opts.wave64
            && opts.vgprs != 0
            && opts.stage == ShaderStage::Compute
            && !has_harness
        {
            let rows = vgpr_array_len.saturating_sub(u32::from(opts.vgprs)).max(1);
            max_waves * rows * 32 * 4
        } else {
            0
        };
        let scalar_stride = if active
            && !coop_barrier
            && !needs_sync
            && !has_harness
            && opts.probe.is_none()
            && opts.stage == ShaderStage::Compute
            && needs_scalar
            && !(cfg.uses_lds && opts.lds_bytes == 0)
        {
            let max_run = compute_max_rfl_batch(cfg, &uniform_rfl);
            if max_run >= 2 {
                let stage_limit = opts.target.lds_limits.compute;
                let guest_lds_bytes = opts
                    .lds_bytes
                    .div_ceil(4)
                    .saturating_mul(4)
                    .saturating_add(if cfg.uses_lds { 4 } else { 0 });
                let headroom = stage_limit
                    .saturating_sub(guest_lds_bytes)
                    .saturating_sub(shared_vgpr_bytes)
                    .saturating_sub(base_lds_bytes);
                let per_slot_bytes = max_waves * 2 * 4;
                let max_slots = (1 + (headroom.min(4096) / per_slot_bytes.max(1))).min(8);
                let cap_pow2 = 1u32 << (31 - max_slots.leading_zeros());
                max_run.next_power_of_two().min(cap_pow2)
            } else {
                1
            }
        } else {
            1
        };
        let reserved_lds_bytes = base_lds_bytes
            + if needs_scalar {
                max_waves * 2 * (scalar_stride - 1) * 4
            } else {
                0
            };

        Self {
            active,
            coop_barrier,
            total_threads,
            num_warps,
            max_waves,
            always_has_partner,
            needs_ballot,
            needs_scalar,
            needs_xfer,
            needs_lds_sync,
            needs_sync,
            scalar_stride,
            reserved_lds_bytes,
        }
    }
}

impl Wave64Vars {
    pub fn new(
        plan: Wave64Plan,
        uniform_readfirstlanes: HashSet<usize>,
        local_ballots: HashSet<usize>,
    ) -> Self {
        Self {
            plan,
            uniform_readfirstlanes,
            local_ballots,
            ..Self::default()
        }
    }

    pub fn active(&self) -> bool {
        self.plan.active
    }
}

impl<'a> LoweringCtx<'a> {
    pub(crate) fn w64_init_entry(&mut self) {
        if !self.w64.plan.active {
            return;
        }
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        if self.w64.plan.needs_ballot
            || self.w64.plan.needs_scalar
            || self.w64.plan.needs_xfer
            || self.w64.plan.needs_lds_sync
        {
            self.w64.ping_var = Some(self.b.local_var_init(u32_ty, zero));
            self.w64.epoch_var = Some(self.b.local_var_init(u32_ty, zero));
        }
        if !self.w64.plan.needs_sync {
            return;
        }
        let sync_var = self.w64_sync_var();
        let lid = self.load_local_invocation_index();
        let max_waves = self.b.const_u32(self.w64.plan.max_waves);
        let bool_ty = self.b.ty_bool();
        let do_init = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[lid, max_waves]);
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(do_init, then_lbl, merge_lbl);
        self.b.label(then_lbl);
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);
        let p = self.b.access_chain(ptr_ty, sync_var, &[lid]);
        self.b.store_workgroup(p, zero);
        self.b.branch(merge_lbl);
        self.b.label(merge_lbl);
        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sem = self.b.const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
        self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem]);
        self.invalidate_cache();
    }

    pub(crate) fn w64_initial_exec_mask(&mut self) -> (u32, u32) {
        let total = match super::whole_waves(self.opts) {
            Some(_) => self.opts.workgroup_size.iter().map(|&t| t.max(1)).product(),
            None => self.w64.plan.total_threads,
        };
        if total.is_multiple_of(64) {
            let all = self.b.const_u32(0xFFFF_FFFF);
            return (all, all);
        }
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let v_wave = self.w64_wave_id();
        let c6 = self.b.const_u32(6);
        let base = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[v_wave, c6]);
        let total_c = self.b.const_u32(total);
        let rem = self.b.emit_res(OP_I_SUB, u32_ty, &[total_c, base]);
        let c0 = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let c32 = self.b.const_u32(32);
        let c64 = self.b.const_u32(64);
        let all = self.b.const_u32(0xFFFF_FFFF);

        let c31 = self.b.const_u32(31);
        let ge32 = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[rem, c32]);
        let lo_by = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[rem, c31]);
        let lo_sh = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[c1, lo_by]);
        let lo_part = self.b.emit_res(OP_I_SUB, u32_ty, &[lo_sh, c1]);
        let lo = self.b.select(u32_ty, ge32, all, lo_part);

        let ge64 = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[rem, c64]);
        let gt32 = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[rem, c32]);
        let hi_cnt = self.b.emit_res(OP_I_SUB, u32_ty, &[rem, c32]);
        let hi_by = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[hi_cnt, c31]);
        let hi_sh = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[c1, hi_by]);
        let hi_part = self.b.emit_res(OP_I_SUB, u32_ty, &[hi_sh, c1]);
        let hi_partial = self.b.select(u32_ty, gt32, hi_part, c0);
        let hi = self.b.select(u32_ty, ge64, all, hi_partial);
        (lo, hi)
    }

    pub(crate) fn w64_wave_id(&mut self) -> u32 {
        let lid = self.load_local_invocation_index();
        let u32_ty = self.b.ty_u32();
        let c6 = self.b.const_u32(6);
        self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[lid, c6])
    }

    pub(crate) fn w64_lane_id(&mut self) -> u32 {
        let lid = self.load_local_invocation_index();
        let u32_ty = self.b.ty_u32();
        let c63 = self.b.const_u32(63);
        self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lid, c63])
    }

    pub(crate) fn w64_lane_bit_from_mask(&mut self, lo: u32, hi: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let v_lane = self.w64_lane_id();
        let c32 = self.b.const_u32(32);
        let c31 = self.b.const_u32(31);
        let c1 = self.b.const_u32(1);
        let c0 = self.b.const_u32(0);
        let is_hi = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[v_lane, c32]);
        let word = self.b.select(u32_ty, is_hi, hi, lo);
        let bit_idx = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[v_lane, c31]);
        let bit = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[c1, bit_idx]);
        let masked = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[word, bit]);
        self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[masked, c0])
    }

    fn w64_wg_array(&mut self, len: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let arr_ty = self.b.ty_array(u32_ty, len.max(1));
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, arr_ty);
        let id = self.b.global_var(ptr_ty, SC_WORKGROUP);
        self.b.add_interface_var(id);
        id
    }

    fn w64_sync_var(&mut self) -> u32 {
        if let Some(id) = self.w64.sync_var {
            return id;
        }
        let id = self.w64_wg_array(self.w64.plan.max_waves);
        self.w64.sync_var = Some(id);
        id
    }

    fn w64_ballot_var(&mut self) -> u32 {
        if let Some(id) = self.w64.ballot_var {
            return id;
        }
        let id = self.w64_wg_array(self.w64.plan.max_waves * 4);
        self.w64.ballot_var = Some(id);
        id
    }

    fn w64_scalar_var(&mut self) -> u32 {
        if let Some(id) = self.w64.scalar_var {
            return id;
        }
        let stride = self.w64.plan.scalar_stride.max(1);
        let id = self.w64_wg_array(self.w64.plan.max_waves * 2 * stride);
        self.w64.scalar_var = Some(id);
        id
    }

    fn w64_scalar_slot_base(&mut self, v_wave: u32, ping: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let c1 = self.b.const_u32(1);
        let w2 = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[v_wave, c1]);
        let pair = self.b.emit_res(OP_I_ADD, u32_ty, &[w2, ping]);
        let stride = self.w64.plan.scalar_stride.max(1);
        debug_assert!(stride.is_power_of_two());
        if stride <= 1 {
            pair
        } else {
            let sh = self.b.const_u32(stride.trailing_zeros());
            self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[pair, sh])
        }
    }

    fn w64_xfer_var(&mut self) -> u32 {
        if let Some(id) = self.w64.xfer_var {
            return id;
        }
        let id = self.w64_wg_array(self.w64.plan.max_waves * 128);
        self.w64.xfer_var = Some(id);
        id
    }

    fn w64_ping_var(&mut self) -> u32 {
        if let Some(id) = self.w64.ping_var {
            return id;
        }
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        let id = self.b.local_var_init(u32_ty, zero);
        self.w64.ping_var = Some(id);
        id
    }

    fn w64_epoch_var(&mut self) -> u32 {
        if let Some(id) = self.w64.epoch_var {
            return id;
        }
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        let id = self.b.local_var_init(u32_ty, zero);
        self.w64.epoch_var = Some(id);
        id
    }

    fn w64_next_ping(&mut self) -> u32 {
        let u32_ty = self.b.ty_u32();
        let var = self.w64_ping_var();
        let ping = self.b.load(u32_ty, var);
        let c1 = self.b.const_u32(1);
        let next = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[ping, c1]);
        self.b.store(var, next);
        ping
    }

    fn w64_next_epoch(&mut self) -> u32 {
        let u32_ty = self.b.ty_u32();
        let var = self.w64_epoch_var();
        let epoch = self.b.load(u32_ty, var);
        let c2 = self.b.const_u32(2);
        let next = self.b.emit_res(OP_I_ADD, u32_ty, &[epoch, c2]);
        self.b.store(var, next);
        next
    }

    fn w64_advance_ping(&mut self) -> (u32, u32) {
        let ping = self.w64_next_ping();
        let next = self.w64_next_epoch();
        (ping, next)
    }

    fn w64_has_partner(&mut self, v_wave: u32) -> u32 {
        if self.w64.plan.always_has_partner {
            return self.b.const_bool(true);
        }
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let c6 = self.b.const_u32(6);
        let c32 = self.b.const_u32(32);
        let base = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[v_wave, c6]);
        let partner = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[base, c32]);
        let total = self.b.const_u32(self.w64.plan.total_threads);
        self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[partner, total])
    }

    fn w64_pair_sync(&mut self, v_wave: u32, target_epoch: u32) {
        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sem_ar = self
            .b
            .const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
        // Single-wave workgroups and uniform prologue calls under `coop_barrier` (e.g.
        // `init_exec` before `lower_coop_state_machine` when `needs_sync == false`) synchronize
        // directly via a workgroup-uniform barrier without allocating `sync_var`.
        if self.w64.plan.max_waves <= 1 || !self.w64.plan.needs_sync {
            self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem_ar]);
            self.invalidate_cache();
            return;
        }
        let void_ty = self.b.ty_void();
        let fn_id = self.get_or_emit_w64_pair_sync_fn();
        self.b.func_call(void_ty, fn_id, &[v_wave, target_epoch]);
    }

    fn get_or_emit_w64_pair_sync_fn(&mut self) -> u32 {
        if let Some(fn_id) = self.w64_pair_sync_fn {
            return fn_id;
        }
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        let void_ty = self.b.ty_void();
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let bool_ty = self.b.ty_bool();

        let saved_cache = std::mem::take(&mut self.cache);
        let (state, p) = self.b.begin_helper_function(
            "w64 pair sync",
            void_ty,
            &[u32_ty, u32_ty],
            FUNC_CONTROL_NONE,
        );
        let (v_wave, target_epoch) = (p[0], p[1]);

        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sub = self.b.const_u32(SCOPE_SUBGROUP);
        let sem_ar = self
            .b
            .const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
        let sem_rel = self.b.const_u32(MEM_SEM_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
        let sem_acq = self.b.const_u32(MEM_SEM_ACQUIRE | MEM_SEM_WORKGROUP_MEMORY);
        let c1 = self.b.const_u32(1);
        let zero_i = self.b.const_i32(0);

        self.b.emit(OP_CONTROL_BARRIER, &[sub, sub, sem_ar]);

        let elected = self.b.emit_res(OP_GROUP_NON_UNIFORM_ELECT, bool_ty, &[sub]);
        let do_sync = if self.w64.plan.always_has_partner {
            elected
        } else {
            let hp = self.w64_has_partner(v_wave);
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[elected, hp])
        };

        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(do_sync, then_lbl, merge_lbl);

        self.b.label(then_lbl);
        let sync_var = self.w64_sync_var();
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);
        let sync_ptr = self.b.access_chain(ptr_ty, sync_var, &[v_wave]);
        let _old = self
            .b
            .emit_res(OP_ATOMIC_I_ADD, u32_ty, &[sync_ptr, wg, sem_rel, c1]);

        let c0 = self.b.const_u32(0);
        // Bounded safety spin cap (~4M iterations) prevents permanent GPU hangs
        // (`Xid 109 CTX SWITCH TIMEOUT`) if a pathological shader ever diverges
        // between half-warps despite static Wave64 uniformity.
        let spin_limit = self.b.const_u32(1 << 22);
        let spins_var = self.b.temp_var(u32_ty, c0);

        let spin_hdr = self.b.alloc_id();
        let spin_body = self.b.alloc_id();
        let spin_cont = self.b.alloc_id();
        let spin_merge = self.b.alloc_id();
        self.b.branch(spin_hdr);

        self.b.label(spin_hdr);
        let cur = self
            .b
            .emit_res(OP_ATOMIC_OR, u32_ty, &[sync_ptr, wg, sem_acq, c0]);
        let diff = self.b.emit_res(OP_I_SUB, u32_ty, &[cur, target_epoch]);
        let diff_i = self.b.bitcast(i32_ty, diff);
        let behind = self.b.emit_res(OP_S_LESS_THAN, bool_ty, &[diff_i, zero_i]);
        let spins = self.b.load(u32_ty, spins_var);
        let under_cap = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[spins, spin_limit]);
        let wait = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[behind, under_cap]);
        self.b.loop_merge(spin_merge, spin_cont);
        self.b.branch_cond(wait, spin_body, spin_merge);

        self.b.label(spin_body);
        let next_spins = self.b.emit_res(OP_I_ADD, u32_ty, &[spins, c1]);
        self.b.store(spins_var, next_spins);
        self.b.branch(spin_cont);

        self.b.label(spin_cont);
        self.b.branch(spin_hdr);

        self.b.label(spin_merge);
        self.b.branch(merge_lbl);

        self.b.label(merge_lbl);
        self.b.emit(OP_CONTROL_BARRIER, &[sub, sub, sem_ar]);
        self.b.ret();

        let fn_id = self.b.end_helper_function(state);
        self.b.name(fn_id, "w64_pair_sync");
        self.invalidate_cache();
        self.cache = saved_cache;
        self.w64_pair_sync_fn = Some(fn_id);
        fn_id
    }

    /// Must be called at wave-uniform control flow (never inside `in_region` / `emit_guarded`)
    /// and before computing any SSA values that would live across a cooperative yield.
    pub(crate) fn w64_lds_sync(&mut self) {
        debug_assert!(!self.in_region, "w64_lds_sync called inside divergent EXEC region");
        self.w64_lds_written = false;
        self.w64_lds_read = false;
        if self.w64.coop.is_some() {
            self.coop_yield(false);
        } else if self.w64_hoist.is_some() {
            self.w64_hoist_yield(&[]);
        } else if self.w64.plan.max_waves <= 1 {
            let wg = self.b.const_u32(SCOPE_WORKGROUP);
            let sem_ar = self
                .b
                .const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
            self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem_ar]);
            self.invalidate_cache();
        } else {
            let v_wave = self.w64_wave_id();
            let target_epoch = self.w64_next_epoch();
            self.w64_pair_sync(v_wave, target_epoch);
        }
    }

    pub(crate) fn w64_ballot(&mut self, eff_bool: u32) -> (u32, u32) {
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
        let u32_ty = self.b.ty_u32();
        let uvec4_ty = self.b.ty_uvec4();
        let sub = self.b.const_u32(SCOPE_SUBGROUP);
        let hw_ballot = self
            .b
            .emit_res(OP_GROUP_NON_UNIFORM_BALLOT, uvec4_ty, &[sub, eff_bool]);
        let hw_lo = self.b.composite_extract(u32_ty, hw_ballot, 0);
        let c0 = self.b.const_u32(0);
        self.w64_exchange_halves(hw_lo, c0)
    }

    pub(crate) fn w64_exchange_halves(&mut self, word: u32, absent: u32) -> (u32, u32) {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let sub = self.b.const_u32(SCOPE_SUBGROUP);
        let v_wave = self.w64_wave_id();
        let lid = self.load_local_invocation_index();
        let c5 = self.b.const_u32(5);
        let c1 = self.b.const_u32(1);
        let c2 = self.b.const_u32(2);
        let shifted = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[lid, c5]);
        let is_hi = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[shifted, c1]);

        let (ping, target_epoch) = self.w64_advance_ping();
        // base = v_wave * 4 + ping * 2
        let w4 = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[v_wave, c2]);
        let p2 = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[ping, c1]);
        let base = self.b.emit_res(OP_I_ADD, u32_ty, &[w4, p2]);
        let my_slot = self.b.emit_res(OP_I_ADD, u32_ty, &[base, is_hi]);

        let ballot_var = self.w64_ballot_var();
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);

        let elected = self.b.emit_res(OP_GROUP_NON_UNIFORM_ELECT, bool_ty, &[sub]);
        let write_lbl = self.b.alloc_id();
        let write_merge = self.b.alloc_id();
        self.b.selection_merge(write_merge);
        self.b.branch_cond(elected, write_lbl, write_merge);
        self.b.label(write_lbl);
        let p_mine = self.b.access_chain(ptr_ty, ballot_var, &[my_slot]);
        self.b.store_workgroup(p_mine, word);
        if !self.w64.plan.always_has_partner {
            let hp = self.w64_has_partner(v_wave);
            let zero_hi_lbl = self.b.alloc_id();
            let zero_hi_merge = self.b.alloc_id();
            self.b.selection_merge(zero_hi_merge);
            self.b.branch_cond(hp, zero_hi_merge, zero_hi_lbl);
            self.b.label(zero_hi_lbl);
            let hi_slot = self.b.emit_res(OP_I_ADD, u32_ty, &[base, c1]);
            let p_hi = self.b.access_chain(ptr_ty, ballot_var, &[hi_slot]);
            self.b.store_workgroup(p_hi, absent);
            self.b.branch(zero_hi_merge);
            self.b.label(zero_hi_merge);
        }
        self.b.branch(write_merge);
        self.b.label(write_merge);

        let base = if self.w64_yield_splits_blocks() {
            self.coop_sync_1(base)
        } else {
            self.w64_pair_sync(v_wave, target_epoch);
            base
        };

        let p0 = self.b.access_chain(ptr_ty, ballot_var, &[base]);
        let hi_idx = self.b.emit_res(OP_I_ADD, u32_ty, &[base, c1]);
        let p1 = self.b.access_chain(ptr_ty, ballot_var, &[hi_idx]);
        let lo = self.b.load_workgroup(u32_ty, p0);
        let hi = self.b.load_workgroup(u32_ty, p1);
        (lo, hi)
    }

    pub(crate) fn w64_first_active_lane(&mut self, lo: u32, hi: u32) -> (u32, u32) {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let c0 = self.b.const_u32(0);
        let c32 = self.b.const_u32(32);
        let lo_nz = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[lo, c0]);
        let hi_nz = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[hi, c0]);
        let any = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[lo_nz, hi_nz]);
        let lo_lsb = self.b.glsl(u32_ty, GLSL_FIND_I_LSB, &[lo]);
        let hi_lsb_raw = self.b.glsl(u32_ty, GLSL_FIND_I_LSB, &[hi]);
        let hi_lsb = self.b.emit_res(OP_I_ADD, u32_ty, &[hi_lsb_raw, c32]);
        let hi_or_0 = self.b.select(u32_ty, hi_nz, hi_lsb, c0);
        let first = self.b.select(u32_ty, lo_nz, lo_lsb, hi_or_0);
        (first, any)
    }

    pub(crate) fn w64_readfirstlane_uniform(&mut self, src0: u32) -> u32 {
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let c0 = self.b.const_u32(0);
        let c32 = self.b.const_u32(32);
        let lid = self.load_local_invocation_index();
        let hi_bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lid, c32]);
        let is_hi = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[hi_bit, c0]);
        let exec_lo = self.read_sgpr(126);
        let exec_hi = self.read_sgpr(127);
        let my_exec = self.b.select(u32_ty, is_hi, exec_hi, exec_lo);
        let has_any = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[my_exec, c0]);
        let lsb = self.b.glsl(u32_ty, GLSL_FIND_I_LSB, &[my_exec]);
        let lane = self.b.select(u32_ty, has_any, lsb, c0);
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        self.b
            .emit_res(OP_GROUP_NON_UNIFORM_BROADCAST, u32_ty, &[scope, src0, lane])
    }

    /// Batched cross-half `v_readfirstlane_b32`: readfirstlanes under the same `EXEC` mask share
    /// one `w64_first_active_lane`, one `if (v_lane == first_lane)` branch, and one `w64_pair_sync`.
    pub(crate) fn w64_readfirstlane_batch(&mut self, srcs: &[u32]) -> Vec<u32> {
        debug_assert!(!srcs.is_empty() && srcs.len() <= self.w64.plan.scalar_stride.max(1) as usize);
        debug_assert!(!self.w64_yield_splits_blocks());
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let lo = self.read_sgpr(126);
        let hi = self.read_sgpr(127);
        let (first_lane, _) = self.w64_first_active_lane(lo, hi);
        let v_lane = self.w64_lane_id();
        let v_wave = self.w64_wave_id();
        let (ping, target_epoch) = self.w64_advance_ping();
        let base = self.w64_scalar_slot_base(v_wave, ping);
        let batch_var = self.w64_scalar_var();
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);

        let is_first = self.b.emit_res(OP_I_EQUAL, bool_ty, &[v_lane, first_lane]);
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(is_first, then_lbl, merge_lbl);
        self.b.label(then_lbl);
        for (j, &src0) in srcs.iter().enumerate() {
            let idx = if j == 0 {
                base
            } else {
                let jc = self.b.const_u32(j as u32);
                self.b.emit_res(OP_I_ADD, u32_ty, &[base, jc])
            };
            let p = self.b.access_chain(ptr_ty, batch_var, &[idx]);
            self.b.store_workgroup(p, src0);
        }
        self.b.branch(merge_lbl);
        self.b.label(merge_lbl);

        self.w64_pair_sync(v_wave, target_epoch);

        let mut out = Vec::with_capacity(srcs.len());
        for j in 0..srcs.len() {
            let idx = if j == 0 {
                base
            } else {
                let jc = self.b.const_u32(j as u32);
                self.b.emit_res(OP_I_ADD, u32_ty, &[base, jc])
            };
            let p = self.b.access_chain(ptr_ty, batch_var, &[idx]);
            out.push(self.b.load_workgroup(u32_ty, p));
        }
        out
    }

    pub(crate) fn w64_readfirstlane(&mut self, src0: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let lo = self.read_sgpr(126);
        let hi = self.read_sgpr(127);
        let (first_lane, _) = self.w64_first_active_lane(lo, hi);
        let v_lane = self.w64_lane_id();
        let v_wave = self.w64_wave_id();
        let (ping, target_epoch) = self.w64_advance_ping();
        let slot = self.w64_scalar_slot_base(v_wave, ping);
        let scalar_var = self.w64_scalar_var();
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);

        let is_first = self.b.emit_res(OP_I_EQUAL, bool_ty, &[v_lane, first_lane]);
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(is_first, then_lbl, merge_lbl);
        self.b.label(then_lbl);
        let p = self.b.access_chain(ptr_ty, scalar_var, &[slot]);
        self.b.store_workgroup(p, src0);
        self.b.branch(merge_lbl);
        self.b.label(merge_lbl);

        let slot = if self.w64_yield_splits_blocks() {
            self.coop_sync_1(slot)
        } else {
            self.w64_pair_sync(v_wave, target_epoch);
            slot
        };

        let p = self.b.access_chain(ptr_ty, scalar_var, &[slot]);
        self.b.load_workgroup(u32_ty, p)
    }

    pub(crate) fn w64_shuffle(&mut self, val: u32, target_lane: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let c0 = self.b.const_u32(0);
        let c6 = self.b.const_u32(6);
        let c7 = self.b.const_u32(7);
        let c32 = self.b.const_u32(32);
        let c63 = self.b.const_u32(63);
        let v_wave = self.w64_wave_id();
        let v_lane = self.w64_lane_id();
        let (ping, target_epoch) = self.w64_advance_ping();
        // base = v_wave * 128 + ping * 64
        let w128 = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[v_wave, c7]);
        let p64 = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[ping, c6]);
        let base = self.b.emit_res(OP_I_ADD, u32_ty, &[w128, p64]);
        let xfer_var = self.w64_xfer_var();
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);

        let w_idx = self.b.emit_res(OP_I_ADD, u32_ty, &[base, v_lane]);
        let w_ptr = self.b.access_chain(ptr_ty, xfer_var, &[w_idx]);
        self.b.store_workgroup(w_ptr, val);

        if !self.w64.plan.always_has_partner {
            let hp = self.w64_has_partner(v_wave);
            let z_lbl = self.b.alloc_id();
            let z_merge = self.b.alloc_id();
            self.b.selection_merge(z_merge);
            self.b.branch_cond(hp, z_merge, z_lbl);
            self.b.label(z_lbl);
            let hi_lane = self.b.emit_res(OP_I_ADD, u32_ty, &[v_lane, c32]);
            let z_idx = self.b.emit_res(OP_I_ADD, u32_ty, &[base, hi_lane]);
            let z_ptr = self.b.access_chain(ptr_ty, xfer_var, &[z_idx]);
            self.b.store_workgroup(z_ptr, c0);
            self.b.branch(z_merge);
            self.b.label(z_merge);
        }

        let (base, target_lane) = if self.w64_yield_splits_blocks() {
            let r = self.coop_sync_vals(&[base, target_lane]);
            (r[0], r[1])
        } else {
            self.w64_pair_sync(v_wave, target_epoch);
            (base, target_lane)
        };

        let clamped_lane = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[target_lane, c63]);
        let r_idx = self.b.emit_res(OP_I_ADD, u32_ty, &[base, clamped_lane]);
        let r_ptr = self.b.access_chain(ptr_ty, xfer_var, &[r_idx]);
        self.b.load_workgroup(u32_ty, r_ptr)
    }

    pub(crate) fn w64_ds_append_consume(&mut self, atomic_op: u32, at: u32, lanes: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let lo = self.read_sgpr(126);
        let hi = self.read_sgpr(127);
        let (first_lane, any) = self.w64_first_active_lane(lo, hi);
        let v_lane = self.w64_lane_id();
        let v_wave = self.w64_wave_id();
        let (ping, target_epoch) = self.w64_advance_ping();
        let slot = self.w64_scalar_slot_base(v_wave, ping);
        let scalar_var = self.w64_scalar_var();
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);

        let is_first = self.b.emit_res(OP_I_EQUAL, bool_ty, &[v_lane, first_lane]);
        let do_atomic = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[any, is_first]);
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(do_atomic, then_lbl, merge_lbl);
        self.b.label(then_lbl);
        self.invalidate_cache();
        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sem = self.b.const_u32(MEM_SEM_NONE);
        let old = self.lds_access(at, |ctx, lds_ptr| {
            ctx.b.emit_res(atomic_op, u32_ty, &[lds_ptr, wg, sem, lanes])
        });
        let s_ptr = self.b.access_chain(ptr_ty, scalar_var, &[slot]);
        self.b.store_workgroup(s_ptr, old);
        self.b.branch(merge_lbl);
        self.b.label(merge_lbl);
        self.invalidate_cache();

        let slot = if self.w64_yield_splits_blocks() {
            self.coop_sync_1(slot)
        } else {
            self.w64_pair_sync(v_wave, target_epoch);
            slot
        };

        let s_ptr = self.b.access_chain(ptr_ty, scalar_var, &[slot]);
        self.b.load_workgroup(u32_ty, s_ptr)
    }

    fn coop_sync_1(&mut self, v0: u32) -> u32 {
        if self.w64_hoist.is_some() {
            return self.w64_hoist_yield(&[v0])[0];
        }
        let u32_ty = self.b.ty_u32();
        let t0 = self.w64.coop.as_ref().expect("coop_sync_1").tmp_vars[0];
        self.b.store(t0, v0);
        self.coop_yield(false);
        self.b.load(u32_ty, t0)
    }

    fn coop_sync_vals(&mut self, vals: &[u32]) -> Vec<u32> {
        if self.w64_hoist.is_some() {
            return self.w64_hoist_yield(vals);
        }
        let u32_ty = self.b.ty_u32();
        let tmps = self.w64.coop.as_ref().expect("coop_sync_vals").tmp_vars;
        debug_assert!(vals.len() <= tmps.len());
        for (&v, &t) in vals.iter().zip(tmps.iter()) {
            self.b.store(t, v);
        }
        self.coop_yield(false);
        tmps[..vals.len()]
            .iter()
            .map(|&t| self.b.load(u32_ty, t))
            .collect()
    }

    pub(crate) fn coop_yield(&mut self, wait_barrier: bool) {
        assert_eq!(
            self.coop_inline_depth, 0,
            "coop_yield called inside an inline yield-free region"
        );
        self.close_fused_group();
        debug_assert!(
            !self.in_region,
            "coop_yield called inside a divergent lane region"
        );
        let coop = self.w64.coop.as_mut().expect("coop_yield requires coop_mode");
        let cont_pc = coop.next_pc;
        coop.next_pc += 1;
        let cont_lbl = self.b.alloc_id();
        coop.cases.push((cont_pc, cont_lbl));
        let pc_var = coop.pc_var;
        let state_var = coop.state_var;
        let yield_var = coop.yield_var;
        let switch_merge = coop.switch_merge;

        let pc_c = self.b.const_u32(cont_pc);
        let c_true = self.b.const_bool(true);
        self.b.store(pc_var, pc_c);
        self.b.store(yield_var, c_true);
        if wait_barrier {
            let c1 = self.b.const_u32(1);
            self.b.store(state_var, c1);
        }
        self.b.branch(switch_merge);

        self.b.label(cont_lbl);
        self.invalidate_cache();
    }

    fn coop_reserve_pc(&mut self) -> u32 {
        let coop = self.w64.coop.as_mut().expect("coop active");
        let pc = coop.next_pc;
        coop.next_pc += 1;
        pc
    }

    fn coop_begin_case(&mut self, pc: u32) {
        let lbl = self.b.alloc_id();
        self.w64
            .coop
            .as_mut()
            .expect("coop active")
            .cases
            .push((pc, lbl));
        self.b.label(lbl);
        self.invalidate_cache();
    }

    fn coop_jump_pc(&mut self, pc: u32) {
        let (pc_var, switch_merge) = {
            let coop = self.w64.coop.as_ref().expect("coop active");
            (coop.pc_var, coop.switch_merge)
        };
        let pc_c = self.b.const_u32(pc);
        self.b.store(pc_var, pc_c);
        self.b.branch(switch_merge);
    }

    fn coop_finish_warp(&mut self) {
        let (pc_var, state_var, yield_var, switch_merge) = {
            let coop = self.w64.coop.as_ref().expect("coop active");
            (coop.pc_var, coop.state_var, coop.yield_var, coop.switch_merge)
        };
        let end_pc = self.b.const_u32(u32::MAX);
        let c2 = self.b.const_u32(2);
        let c_true = self.b.const_bool(true);
        self.b.store(pc_var, end_pc);
        self.b.store(state_var, c2);
        self.b.store(yield_var, c_true);
        self.b.branch(switch_merge);
    }

    fn lower_coop_region(
        &mut self,
        region: &Region,
        block_yields: &[bool],
        local_meta: Option<&CoopLocalMeta>,
        cont_live: Option<(&[bool; 128], bool, &[bool])>,
        coop_loops: &mut Vec<(u32, u32, bool)>,
    ) -> Result<bool, SpirvError> {
        if region_is_coop_inlineable(region, block_yields, 0) {
            self.coop_inline_depth += 1;
            let res = self.lower_region(region);
            self.coop_inline_depth -= 1;
            return res;
        }
        if !matches!(region, Region::Seq(_))
            && let Some(meta) = local_meta
            && let Some((_, half_meta)) = meta
                .env(
                    self.cfg,
                    &self.lane_regs,
                    &self.w64.uniform_readfirstlanes,
                    &self.exec_in,
                )
                .find_local_half_prefix(std::slice::from_ref(region), block_yields, cont_live)
        {
            let prev_half = self.w64_local_half;
            let prev_scc = std::mem::replace(&mut self.w64_local_scc64, half_meta.scc64);
            let prev_gwf = std::mem::replace(
                &mut self.w64_guarded_waterfalls,
                half_meta.guarded_waterfalls,
            );
            let prev_vcc = std::mem::replace(
                &mut self.w64_local_vcc_branches,
                half_meta.local_vcc_branches,
            );
            self.w64_local_half = true;
            self.coop_inline_depth += 1;
            let res = self.lower_region(region);
            self.coop_inline_depth -= 1;
            self.w64_local_half = prev_half;
            self.w64_local_scc64 = prev_scc;
            self.w64_guarded_waterfalls = prev_gwf;
            self.w64_local_vcc_branches = prev_vcc;
            return res;
        }
        match region {
            Region::Block(b) => {
                self.lower_block_body(&self.cfg.blocks[*b])?;
                Ok(false)
            }
            Region::End(b) => {
                self.lower_block_body(&self.cfg.blocks[*b])?;
                self.coop_finish_warp();
                Ok(true)
            }
            Region::Return => {
                self.coop_finish_warp();
                Ok(true)
            }
            Region::Seq(items) => {
                let mut i = 0usize;
                while i < items.len() {
                    let next_live = items[i + 1..]
                        .iter()
                        .find(|r| !region_is_empty(r))
                        .map_or(cont_live, |next_r| match next_r {
                            Region::Return => local_meta.map(|meta| {
                                (
                                    &[false; 128] as &[bool; 128],
                                    false,
                                    meta.no_lanes_live.as_slice(),
                                )
                            }),
                            _ => local_meta.and_then(|meta| {
                                region_entry_block(next_r).map(|b| {
                                    (
                                        &meta.live_in[b],
                                        meta.scc_live_in[b],
                                        meta.lane_live_in[b].as_slice(),
                                    )
                                })
                            }),
                        });
                    if items[i..].iter().any(|r| region_has_yield(r, block_yields))
                        && let Some(meta) = local_meta
                        && let Some((len, half_meta)) = meta
                            .env(
                                self.cfg,
                                &self.lane_regs,
                                &self.w64.uniform_readfirstlanes,
                                &self.exec_in,
                            )
                            .find_local_half_prefix(&items[i..], block_yields, cont_live)
                    {
                        let prev_half = self.w64_local_half;
                        let prev_scc =
                            std::mem::replace(&mut self.w64_local_scc64, half_meta.scc64);
                        let prev_gwf = std::mem::replace(
                            &mut self.w64_guarded_waterfalls,
                            half_meta.guarded_waterfalls,
                        );
                        let prev_vcc = std::mem::replace(
                            &mut self.w64_local_vcc_branches,
                            half_meta.local_vcc_branches,
                        );
                        self.w64_local_half = true;
                        self.coop_inline_depth += 1;
                        let mut ended = false;
                        let mut res = Ok(());
                        for item in &items[i..i + len] {
                            match self.lower_region(item) {
                                Ok(e) => {
                                    if e {
                                        ended = true;
                                        break;
                                    }
                                }
                                Err(err) => {
                                    res = Err(err);
                                    break;
                                }
                            }
                        }
                        self.coop_inline_depth -= 1;
                        self.w64_local_half = prev_half;
                        self.w64_local_scc64 = prev_scc;
                        self.w64_guarded_waterfalls = prev_gwf;
                        self.w64_local_vcc_branches = prev_vcc;
                        res?;
                        if ended {
                            return Ok(true);
                        }
                        i += len;
                        continue;
                    }
                    if self.lower_coop_region(
                        &items[i],
                        block_yields,
                        local_meta,
                        next_live,
                        coop_loops,
                    )? {
                        return Ok(true);
                    }
                    i += 1;
                }
                Ok(false)
            }
            Region::If {
                header,
                cond_op,
                then_body,
                else_body,
            } => {
                self.lower_block_body(&self.cfg.blocks[*header])?;
                let cond = self.eval_branch_cond(cond_op);
                let u32_ty = self.b.ty_u32();
                let then_pc = self.coop_reserve_pc();
                let merge_pc = self.coop_reserve_pc();
                let else_pc = else_body.as_ref().map(|_| self.coop_reserve_pc());
                let tc = self.b.const_u32(then_pc);
                let fc = self.b.const_u32(else_pc.unwrap_or(merge_pc));
                let next = self.b.select(u32_ty, cond, tc, fc);
                let (pc_var, switch_merge) = {
                    let coop = self.w64.coop.as_ref().expect("coop active");
                    (coop.pc_var, coop.switch_merge)
                };
                self.b.store(pc_var, next);
                self.b.branch(switch_merge);

                self.coop_begin_case(then_pc);
                let then_ended = self.lower_coop_region(
                    then_body,
                    block_yields,
                    local_meta,
                    cont_live,
                    coop_loops,
                )?;
                if !then_ended {
                    self.coop_jump_pc(merge_pc);
                }

                let else_ended = if let (Some(e_pc), Some(else_r)) = (else_pc, else_body) {
                    self.coop_begin_case(e_pc);
                    let ended = self.lower_coop_region(
                        else_r,
                        block_yields,
                        local_meta,
                        cont_live,
                        coop_loops,
                    )?;
                    if !ended {
                        self.coop_jump_pc(merge_pc);
                    }
                    ended
                } else {
                    false
                };

                if then_ended && else_ended {
                    Ok(true)
                } else {
                    self.coop_begin_case(merge_pc);
                    Ok(false)
                }
            }
            Region::Loop(body) => {
                let hdr_pc = self.coop_reserve_pc();
                let merge_pc = self.coop_reserve_pc();
                self.coop_jump_pc(hdr_pc);

                let loop_cont_live = local_meta.and_then(|meta| {
                    region_entry_block(body).map(|b| {
                        (
                            &meta.live_in[b],
                            meta.scc_live_in[b],
                            meta.lane_live_in[b].as_slice(),
                        )
                    })
                });
                self.coop_begin_case(hdr_pc);
                coop_loops.push((merge_pc, hdr_pc, false));
                let body_ended = self.lower_coop_region(
                    body,
                    block_yields,
                    local_meta,
                    loop_cont_live,
                    coop_loops,
                )?;
                if !body_ended {
                    self.coop_jump_pc(hdr_pc);
                }
                let (_, _, broke) = coop_loops.pop().unwrap_or((merge_pc, hdr_pc, true));
                if broke {
                    self.coop_begin_case(merge_pc);
                    Ok(false)
                } else {
                    Ok(true)
                }
            }
            Region::Break => {
                let top = coop_loops
                    .last_mut()
                    .ok_or_else(|| SpirvError::Lowering("coop break outside loop".into()))?;
                top.2 = true;
                let merge_pc = top.0;
                self.coop_jump_pc(merge_pc);
                Ok(true)
            }
            Region::Continue => {
                let hdr_pc = coop_loops
                    .last()
                    .ok_or_else(|| SpirvError::Lowering("coop continue outside loop".into()))?
                    .1;
                self.coop_jump_pc(hdr_pc);
                Ok(true)
            }
            Region::Exit(i) => {
                let var = self.exit_var();
                let v = self.b.const_u32(*i);
                self.b.store(var, v);
                let top = coop_loops
                    .last_mut()
                    .ok_or_else(|| SpirvError::Lowering("coop exit outside loop".into()))?;
                top.2 = true;
                let merge_pc = top.0;
                self.coop_jump_pc(merge_pc);
                Ok(true)
            }
            Region::Dispatch(arms) => {
                if arms.is_empty() {
                    return Ok(false);
                }
                if arms.len() == 1 {
                    return self.lower_coop_region(
                        &arms[0],
                        block_yields,
                        local_meta,
                        cont_live,
                        coop_loops,
                    );
                }
                let var = self.exit_var();
                let u32_ty = self.b.ty_u32();
                let bool_ty = self.b.ty_bool();
                let sel = self.b.load(u32_ty, var);
                let arm_pcs: Vec<u32> = (0..arms.len()).map(|_| self.coop_reserve_pc()).collect();
                let merge_pc = self.coop_reserve_pc();
                let mut next = self.b.const_u32(*arm_pcs.last().unwrap());
                for (i, &pc) in arm_pcs.iter().enumerate().rev().skip(1) {
                    let k = self.b.const_u32(i as u32);
                    let eq = self.b.emit_res(OP_I_EQUAL, bool_ty, &[sel, k]);
                    let pc_c = self.b.const_u32(pc);
                    next = self.b.select(u32_ty, eq, pc_c, next);
                }
                let (pc_var, switch_merge) = {
                    let coop = self.w64.coop.as_ref().expect("coop active");
                    (coop.pc_var, coop.switch_merge)
                };
                self.b.store(pc_var, next);
                self.b.branch(switch_merge);

                let mut all_ended = true;
                for (arm, &pc) in arms.iter().zip(&arm_pcs) {
                    self.coop_begin_case(pc);
                    let ended = self.lower_coop_region(
                        arm,
                        block_yields,
                        local_meta,
                        cont_live,
                        coop_loops,
                    )?;
                    if !ended {
                        all_ended = false;
                        self.coop_jump_pc(merge_pc);
                    }
                }
                if all_ended {
                    Ok(true)
                } else {
                    self.coop_begin_case(merge_pc);
                    Ok(false)
                }
            }
        }
    }

    /// With `maxPreferredMeshWorkGroupInvocations == 32`, multi-subgroup Mesh/Task workgroups run their subgroups serially between
    /// workgroup barriers: spin-waiting between warps deadlocks and non-uniform `OpControlBarrier(Workgroup)` is miscompiled.
    pub(crate) fn lower_coop_state_machine(&mut self) -> Result<(), SpirvError> {
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let ptr_wg_u32 = self.b.ty_ptr(SC_WORKGROUP, u32_ty);
        let c0 = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let c2 = self.b.const_u32(2);
        let c3 = self.b.const_u32(3);
        let c4 = self.b.const_u32(4);
        let c5 = self.b.const_u32(5);
        let end_pc = self.b.const_u32(u32::MAX);
        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sub = self.b.const_u32(SCOPE_SUBGROUP);
        let sem_ar = self
            .b
            .const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
        let sem_rel = self.b.const_u32(MEM_SEM_RELEASE | MEM_SEM_WORKGROUP_MEMORY);

        // Non-NGG Mesh shaders may issue `s_sendmsg(GS_ALLOC_REQ)` from a single wave inside the
        // switch. Emit `OpSetMeshOutputsEXT` uniformly at entry and default-cull all primitives so
        // only primitives actually exported by `exp prim` are rasterized.
        self.init_mesh_outputs_uniform();

        // 3-slot LDS status ring (`24` bytes = 6 u32s): for each slot `s in 0..3`,
        // `coop_mask_var[2*s]` holds the 32-bit `alive` warp mask and `coop_mask_var[2*s + 1]`
        // holds the 32-bit `at_barrier` warp mask. Slot `cur` is read-only, `nxt` is atomic-OR
        // written, and `clr` is zeroed by lane 0.
        let coop_mask_var = self.w64_wg_array(6);
        let c_false = self.b.const_bool(false);
        let c_true = self.b.const_bool(true);
        let pc_var = self.b.local_var_init(u32_ty, c0);
        let state_var = self.b.local_var_init(u32_ty, c0); // 0=READY, 1=BARRIER, 2=DONE
        let yield_var = self.b.local_var_init(bool_ty, c_false);
        let step_var = self.b.local_var_init(u32_ty, c0);
        let tmp_vars = [
            self.b.local_var_init(u32_ty, c0),
            self.b.local_var_init(u32_ty, c0),
            self.b.local_var_init(u32_ty, c0),
            self.b.local_var_init(u32_ty, c0),
        ];
        self.pc_var = Some(pc_var);

        let num_warps = self.w64.plan.num_warps.clamp(1, 32);
        let all_alive_val = if num_warps >= 32 {
            u32::MAX
        } else {
            (1u32 << num_warps) - 1
        };
        let all_alive_c = self.b.const_u32(all_alive_val);
        let lid_entry = self.load_local_invocation_index();
        let is_lane0 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[lid_entry, c0]);
        let init_then = self.b.alloc_id();
        let init_merge = self.b.alloc_id();
        self.b.selection_merge(init_merge);
        self.b.branch_cond(is_lane0, init_then, init_merge);
        self.b.label(init_then);
        let m0 = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[c0]);
        let m1 = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[c1]);
        let m2 = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[c2]);
        let m3 = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[c3]);
        let m4 = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[c4]);
        let m5 = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[c5]);
        self.b.store_workgroup(m0, all_alive_c);
        self.b.store_workgroup(m1, c0);
        self.b.store_workgroup(m2, c0);
        self.b.store_workgroup(m3, c0);
        self.b.store_workgroup(m4, c0);
        self.b.store_workgroup(m5, c0);
        self.b.branch(init_merge);
        self.b.label(init_merge);
        self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem_ar]);
        self.invalidate_cache();

        let loop_hdr = self.b.alloc_id();
        let loop_body = self.b.alloc_id();
        let loop_cont = self.b.alloc_id();
        let loop_merge = self.b.alloc_id();
        self.b.branch(loop_hdr);

        self.b.label(loop_hdr);
        self.invalidate_cache();
        let cur_step = self.b.load(u32_ty, step_var);
        let cur_base = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[cur_step, c1]);
        let cur_alive_ptr = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[cur_base]);
        let alive = self.b.load_workgroup(u32_ty, cur_alive_ptr);
        let keep = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[alive, c0]);
        self.b.loop_merge(loop_merge, loop_cont);
        self.b.branch_cond(keep, loop_body, loop_merge);

        self.b.label(loop_body);
        let cur_bar_idx = self.b.emit_res(OP_I_ADD, u32_ty, &[cur_base, c1]);
        let cur_bar_ptr = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[cur_bar_idx]);
        let at_bar = self.b.load_workgroup(u32_ty, cur_bar_ptr);
        let all_at_bar = self.b.emit_res(OP_I_EQUAL, bool_ty, &[at_bar, alive]);
        let st_in = self.b.load(u32_ty, state_var);
        let is_bar = self.b.emit_res(OP_I_EQUAL, bool_ty, &[st_in, c1]);
        let release = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_bar, all_at_bar]);
        let st_run = self.b.select(u32_ty, release, c0, st_in);
        self.b.store(state_var, st_run);
        let can_run = self.b.emit_res(OP_I_EQUAL, bool_ty, &[st_run, c0]);

        let run_lbl = self.b.alloc_id();
        let run_merge = self.b.alloc_id();
        self.b.selection_merge(run_merge);
        self.b.branch_cond(can_run, run_lbl, run_merge);

        self.b.label(run_lbl);
        self.invalidate_cache();
        self.b.store(yield_var, c_false);
        let inner_hdr = self.b.alloc_id();
        let inner_body = self.b.alloc_id();
        let inner_cont = self.b.alloc_id();
        let inner_merge = self.b.alloc_id();
        self.b.branch(inner_hdr);

        self.b.label(inner_hdr);
        self.invalidate_cache();
        let yielded = self.b.load(bool_ty, yield_var);
        let not_yielded = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[yielded]);
        let st_inner = self.b.load(u32_ty, state_var);
        let is_ready = self.b.emit_res(OP_I_EQUAL, bool_ty, &[st_inner, c0]);
        let inner_keep = self
            .b
            .emit_res(OP_LOGICAL_AND, bool_ty, &[not_yielded, is_ready]);
        self.b.loop_merge(inner_merge, inner_cont);
        self.b.branch_cond(inner_keep, inner_body, inner_merge);

        self.b.label(inner_body);
        self.invalidate_cache();
        let cur_pc = self.b.load(u32_ty, pc_var);
        let switch_merge = self.b.alloc_id();
        let default_lbl = self.b.alloc_id();
        self.b.selection_merge(switch_merge);

        let prefix = self.b.take_body();
        let n_blocks = self.cfg.blocks.len();
        let structured = self.cfg.structure().ok();
        self.w64.coop = Some(CoopState {
            pc_var,
            state_var,
            yield_var,
            switch_merge,
            next_pc: if structured.is_some() { 1 } else { n_blocks as u32 },
            cases: Vec::with_capacity(if structured.is_some() { 16 } else { n_blocks * 2 }),
            tmp_vars,
        });

        if let Some(root_region) = structured {
            let block_yields = compute_block_yields(
                self.cfg,
                &self.w64.plan,
                &self.lane_regs,
                &self.w64.uniform_readfirstlanes,
                &self.w64.local_ballots,
                &self.barriers_left_out,
            );
            let local_meta = if self.w64.active() && self.harness.is_none() {
                Some(CoopLocalMeta::new(self.cfg, self.w64.plan, &self.lane_regs))
            } else {
                None
            };
            let no_live = [false; 128];
            let root_cont_live = local_meta
                .as_ref()
                .map(|m| (&no_live, false, m.no_lanes_live.as_slice()));
            let mut coop_loops = Vec::new();
            self.coop_begin_case(0);
            let ended = self.lower_coop_region(
                &root_region,
                &block_yields,
                local_meta.as_ref(),
                root_cont_live,
                &mut coop_loops,
            )?;
            if !ended {
                self.coop_finish_warp();
            }
        } else {
            for blk_idx in 0..n_blocks {
                let lbl = self.b.alloc_id();
                self.w64
                    .coop
                    .as_mut()
                    .expect("coop active")
                    .cases
                    .push((blk_idx as u32, lbl));
                self.b.label(lbl);
                self.invalidate_cache();
                self.lower_block_body(&self.cfg.blocks[blk_idx])?;
                match &self.cfg.blocks[blk_idx].term {
                    Terminator::Jump(target) => {
                        let tc = self.b.const_u32(*target as u32);
                        self.b.store(pc_var, tc);
                        self.b.branch(switch_merge);
                    }
                    Terminator::Branch {
                        cond_op,
                        taken,
                        not_taken,
                    } => {
                        let cond = self.eval_branch_cond(cond_op);
                        let tc = self.b.const_u32(*taken as u32);
                        let fc = self.b.const_u32(*not_taken as u32);
                        let next = self.b.select(u32_ty, cond, tc, fc);
                        self.b.store(pc_var, next);
                        self.b.branch(switch_merge);
                    }
                    Terminator::Call {
                        dst_sgpr,
                        target,
                        ret_block,
                    } => {
                        let ret_c = self.b.const_u32(*ret_block as u32);
                        self.write_sgpr(*dst_sgpr, ret_c);
                        self.write_sgpr(dst_sgpr.saturating_add(1), c0);
                        let tc = self.b.const_u32(*target as u32);
                        self.b.store(pc_var, tc);
                        self.b.branch(switch_merge);
                    }
                    Terminator::IndirectJump { src_sgpr } => {
                        let dst = self.read_sgpr(*src_sgpr);
                        self.b.store(pc_var, dst);
                        self.b.branch(switch_merge);
                    }
                    Terminator::End => {
                        self.b.store(pc_var, end_pc);
                        self.b.store(state_var, c2);
                        self.b.store(yield_var, c_true);
                        self.b.branch(switch_merge);
                    }
                }
            }
        }

        let coop = self.w64.coop.take().expect("coop active");
        let cases_body = self.b.take_body();
        self.b.put_body(prefix);
        self.b.switch(cur_pc, default_lbl, &coop.cases);
        self.b.append_body(&cases_body);

        self.b.label(default_lbl);
        self.b.store(pc_var, end_pc);
        self.b.store(state_var, c2);
        self.b.store(yield_var, c_true);
        self.b.branch(switch_merge);

        self.b.label(switch_merge);
        self.b.branch(inner_cont);

        self.b.label(inner_cont);
        self.b.branch(inner_hdr);

        self.b.label(inner_merge);
        self.b.branch(run_merge);

        self.b.label(run_merge);
        self.invalidate_cache();
        let step_now = self.b.load(u32_ty, step_var);
        let step_p1 = self.b.emit_res(OP_I_ADD, u32_ty, &[step_now, c1]);
        let step_is2 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[step_now, c2]);
        let nxt = self.b.select(u32_ty, step_is2, c0, step_p1);
        let nxt_p1 = self.b.emit_res(OP_I_ADD, u32_ty, &[nxt, c1]);
        let nxt_is2 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[nxt, c2]);
        let clr = self.b.select(u32_ty, nxt_is2, c0, nxt_p1);

        let st_after = self.b.load(u32_ty, state_var);
        let not_done = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[st_after, c2]);
        let elected = self.b.emit_res(OP_GROUP_NON_UNIFORM_ELECT, bool_ty, &[sub]);
        let do_rep = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[elected, not_done]);
        let rep_then = self.b.alloc_id();
        let rep_merge = self.b.alloc_id();
        self.b.selection_merge(rep_merge);
        self.b.branch_cond(do_rep, rep_then, rep_merge);
        self.b.label(rep_then);
        let lid_rep = self.load_local_invocation_index();
        let wid = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[lid_rep, c5]);
        let warp_bit = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[c1, wid]);
        let nxt_base = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[nxt, c1]);
        let nxt_alive_ptr = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[nxt_base]);
        let _old_a = self
            .b
            .emit_res(OP_ATOMIC_OR, u32_ty, &[nxt_alive_ptr, wg, sem_rel, warp_bit]);
        let is_bar_after = self.b.emit_res(OP_I_EQUAL, bool_ty, &[st_after, c1]);
        let rep_bar_then = self.b.alloc_id();
        let rep_bar_merge = self.b.alloc_id();
        self.b.selection_merge(rep_bar_merge);
        self.b.branch_cond(is_bar_after, rep_bar_then, rep_bar_merge);
        self.b.label(rep_bar_then);
        let nxt_bar_idx = self.b.emit_res(OP_I_ADD, u32_ty, &[nxt_base, c1]);
        let nxt_bar_ptr = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[nxt_bar_idx]);
        let _old_b = self
            .b
            .emit_res(OP_ATOMIC_OR, u32_ty, &[nxt_bar_ptr, wg, sem_rel, warp_bit]);
        self.b.branch(rep_bar_merge);
        self.b.label(rep_bar_merge);
        self.b.branch(rep_merge);
        self.b.label(rep_merge);

        let lid_clr = self.load_local_invocation_index();
        let do_clr = self.b.emit_res(OP_I_EQUAL, bool_ty, &[lid_clr, c0]);
        let clr_then = self.b.alloc_id();
        let clr_merge = self.b.alloc_id();
        self.b.selection_merge(clr_merge);
        self.b.branch_cond(do_clr, clr_then, clr_merge);
        self.b.label(clr_then);
        let clr_base = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[clr, c1]);
        let clr_bar_idx = self.b.emit_res(OP_I_ADD, u32_ty, &[clr_base, c1]);
        let clr_alive_ptr = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[clr_base]);
        let clr_bar_ptr = self.b.access_chain(ptr_wg_u32, coop_mask_var, &[clr_bar_idx]);
        self.b.store_workgroup(clr_alive_ptr, c0);
        self.b.store_workgroup(clr_bar_ptr, c0);
        self.b.branch(clr_merge);
        self.b.label(clr_merge);

        self.b.store(step_var, nxt);
        self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem_ar]);
        self.b.branch(loop_cont);

        self.b.label(loop_cont);
        self.b.branch(loop_hdr);

        self.b.label(loop_merge);
        self.invalidate_cache();
        self.emit_epilogue_return();
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DeferredRflCtx {
    pub var: u32,
    pub stride: u32,
    pub slots: HashMap<usize, u32>,
}

enum UniformPostArm {
    Plain(Option<Region>),
    DeferredRfl {
        region: Region,
        entries: Vec<(usize, u8)>,
    },
}

enum UniformStep {
    LocalHalf {
        start: usize,
        len: usize,
        meta: LocalHalfMeta,
    },
    Plain(usize),
    TopBlock(usize),
    TopIf {
        idx: usize,
        then_local: Option<LocalHalfMeta>,
        else_local: Option<LocalHalfMeta>,
    },
    SplitBarrierIf {
        idx: usize,
        t_pre: Option<Region>,
        e_pre: Option<Region>,
        t_post: UniformPostArm,
        e_post: UniformPostArm,
    },
    /// Depth-0 `If` whose arms hold cross-half yields but no `s_barrier`: arms run under
    /// wave-uniform predicates and every yield's barrier is hoisted to top level (see
    /// `HoistNode`).
    HoistedYieldIf {
        idx: usize,
        then_nodes: Vec<HoistNode>,
        else_nodes: Option<Vec<HoistNode>>,
    },
}

/// Why the hoisting is exact. Outside `w64_local_half` every invocation of a virtual
/// Wave64 holds the same scalar state (SGPRs, SCC, the full 64-bit `EXEC`/`VCC`), so every
/// branch the arm takes (`s_cbranch_execz`/`execnz` test the whole 64-bit `EXEC`, `vccz`/`vccnz`
/// the whole `VCC`, `scc0`/`scc1` the replicated SCC) is taken by both 32-lane halves alike: the
/// arm's control flow is wave-uniform. It is not workgroup-uniform (another wave can skip the
/// arm), which is why an `OpControlBarrier` may not sit inside it on `Wave64::Paired` mesh/task stages.
/// - the barrier is in workgroup-uniform control flow: no exits, no loop around a yield (a
///   `Loop` holding one refuses the plan) and no `s_barrier` in the arm, so every invocation
///   of the workgroup meets the same sequence of hoisted barriers;
/// - a wave that does not take the path runs none of the arm's instructions, as on the console
///   (`s_cbranch_execz` skips the arm when its `EXEC` is zero): its registers, LDS and memory are
///   untouched, it only waits at the barriers;
enum HoistNode {
    Inline(Region),
    LocalHalf(Vec<Region>, LocalHalfMeta),
    Block(usize),
    /// A nested `If` holding yields: its header runs under the open predicates and its
    /// condition becomes one more predicate level.
    If {
        header: usize,
        cond_op: &'static str,
        then_nodes: Vec<HoistNode>,
        else_nodes: Option<Vec<HoistNode>>,
    },
    Loop(Vec<HoistNode>),
    Break,
    Continue,
    Exit(u32),
    Dispatch(Vec<Vec<HoistNode>>),
}

impl HoistNode {
    /// True when the node can leave the rest of the innermost hoisted loop's iteration
    /// (`Break`/`Continue`/`Exit`, or an `If`/`Dispatch` holding one outside a nested hoisted loop).
    fn escapes(&self) -> bool {
        match self {
            HoistNode::Break | HoistNode::Continue | HoistNode::Exit(_) => true,
            HoistNode::If {
                then_nodes,
                else_nodes,
                ..
            } => {
                then_nodes.iter().any(HoistNode::escapes)
                    || else_nodes
                        .as_ref()
                        .is_some_and(|e| e.iter().any(HoistNode::escapes))
            }
            HoistNode::Dispatch(arms) => {
                arms.iter().any(|arm| arm.iter().any(HoistNode::escapes))
            }
            HoistNode::Inline(_)
            | HoistNode::LocalHalf(..)
            | HoistNode::Block(_)
            | HoistNode::Loop(_) => false,
        }
    }

    fn max_loop_depth(&self) -> u32 {
        match self {
            HoistNode::Loop(body) => {
                1 + body.iter().map(HoistNode::max_loop_depth).max().unwrap_or(0)
            }
            HoistNode::If {
                then_nodes,
                else_nodes,
                ..
            } => {
                let t = then_nodes
                    .iter()
                    .map(HoistNode::max_loop_depth)
                    .max()
                    .unwrap_or(0);
                let e = else_nodes
                    .as_ref()
                    .and_then(|e| e.iter().map(HoistNode::max_loop_depth).max())
                    .unwrap_or(0);
                t.max(e)
            }
            HoistNode::Dispatch(arms) => arms
                .iter()
                .flat_map(|arm| arm.iter().map(HoistNode::max_loop_depth))
                .max()
                .unwrap_or(0),
            _ => 0,
        }
    }
}

struct HoistLevel {
    var: u32,
    negate: bool,
    merge: u32,
}

struct HoistLoop {
    active: u32,
    run: u32,
}

#[derive(Default)]
pub(crate) struct HoistCtx {
    levels: Vec<HoistLevel>,
    loops: Vec<HoistLoop>,
    tmp_vars: Vec<u32>,
    yields: u32,
}

pub(crate) struct UniformW64Plan {
    items: Vec<Region>,
    steps: Vec<UniformStep>,
    max_deferred_slots: u32,
}

enum MaskedItem {
    Barrier {
        block: usize,
        inst_idx: usize,
    },
    InstSlice {
        block: usize,
        start: usize,
        end: usize,
        first_in_block: bool,
    },
    ExitBranch {
        header: usize,
        inst_start: usize,
        cond_op: &'static str,
        exit_on_true: bool,
    },
    IfSuffix {
        header: usize,
        inst_start: usize,
        cond_op: &'static str,
        then_body: Region,
        else_body: Option<Region>,
    },
    Region(Region),
}

enum MaskedStep {
    Barrier {
        block: usize,
        inst_idx: usize,
    },
    InstSlice {
        block: usize,
        start: usize,
        end: usize,
        first_in_block: bool,
    },
    ExitBranch {
        header: usize,
        inst_start: usize,
        cond_op: &'static str,
        exit_on_true: bool,
    },
    IfSuffix {
        header: usize,
        inst_start: usize,
        cond_op: &'static str,
        then_body: Region,
        else_body: Option<Region>,
    },
    Body(Region),
}

enum MaskedPostStep {
    InstSlice {
        block: usize,
        start: usize,
        end: usize,
        first_in_block: bool,
    },
    IfSuffix {
        header: usize,
        inst_start: usize,
        cond_op: &'static str,
        then_body: Region,
        else_body: Option<Region>,
    },
    Region(Region),
}

pub(crate) struct MaskedComputePlan {
    pre_steps: Vec<MaskedStep>,
    post_tail: Vec<MaskedPostStep>,
    has_exit: bool,
}

fn region_has_active_barrier(cfg: &Cfg, region: &Region, left_out: &HashSet<usize>) -> bool {
    match region {
        Region::Block(b) | Region::End(b) => cfg.blocks[*b]
            .insts
            .iter()
            .any(|i| i.name() == Some("s_barrier") && !left_out.contains(&i.offset)),
        Region::Seq(items) | Region::Dispatch(items) => items
            .iter()
            .any(|r| region_has_active_barrier(cfg, r, left_out)),
        Region::If {
            header,
            then_body,
            else_body,
            ..
        } => {
            cfg.blocks[*header]
                .insts
                .iter()
                .any(|i| i.name() == Some("s_barrier") && !left_out.contains(&i.offset))
                || region_has_active_barrier(cfg, then_body, left_out)
                || else_body
                    .as_deref()
                    .is_some_and(|e| region_has_active_barrier(cfg, e, left_out))
        }
        Region::Loop(body) => region_has_active_barrier(cfg, body, left_out),
        Region::Break | Region::Continue | Region::Return | Region::Exit(_) => false,
    }
}

fn is_single_active_barrier_block(cfg: &Cfg, b: usize, left_out: &HashSet<usize>) -> bool {
    let insts = &cfg.blocks[b].insts;
    insts.len() == 1
        && insts[0].name() == Some("s_barrier")
        && !left_out.contains(&insts[0].offset)
}

fn region_vec_to_opt(mut items: Vec<Region>) -> Option<Region> {
    items.retain(|r| !region_is_empty(r));
    match items.len() {
        0 => None,
        1 => Some(items.pop().unwrap()),
        _ => Some(Region::Seq(items)),
    }
}

fn split_region_at_single_barrier(
    cfg: &Cfg,
    region: &Region,
    left_out: &HashSet<usize>,
) -> Option<(Option<Region>, Option<Region>)> {
    match region {
        Region::Block(b) if is_single_active_barrier_block(cfg, *b, left_out) => {
            Some((None, None))
        }
        Region::Seq(items) => {
            let mut found: Option<(usize, Option<Region>, Option<Region>)> = None;
            for (idx, item) in items.iter().enumerate() {
                if !region_has_active_barrier(cfg, item, left_out) {
                    continue;
                }
                if found.is_some() {
                    return None;
                }
                let (sub_pre, sub_post) = split_region_at_single_barrier(cfg, item, left_out)?;
                found = Some((idx, sub_pre, sub_post));
            }
            let (idx, sub_pre, sub_post) = found?;
            let mut pre = items[..idx].to_vec();
            if let Some(sp) = sub_pre {
                pre.push(sp);
            }
            let mut post = Vec::new();
            if let Some(sp) = sub_post {
                post.push(sp);
            }
            post.extend_from_slice(&items[idx + 1..]);
            Some((region_vec_to_opt(pre), region_vec_to_opt(post)))
        }
        _ => None,
    }
}

/// Checks whether `arm` (a post-barrier arm of a `SplitBarrierIf`) contains ONLY non-uniform
/// `v_readfirstlane_b32` yields whose destination SGPRs are never read afterwards inside `arm`
/// (so syncing them at the workgroup-uniform `If` merge is 100% equivalent).
#[allow(clippy::too_many_arguments)]
fn analyze_deferred_rfl_arm(
    cfg: &Cfg,
    arm: &Region,
    plan: &Wave64Plan,
    lane_regs: &HashMap<u8, LaneReg>,
    uniform_rfl: &HashSet<usize>,
    local_ballots: &HashSet<usize>,
    left_out: &HashSet<usize>,
    max_slots: usize,
) -> Option<Vec<(usize, u8)>> {
    use crate::gfx10::{Fields, Operand};
    let mut deferred_sgpr = [false; 128];
    let mut written_before = [false; 128];
    let mut entries: Vec<(usize, u8)> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn visit_block(
        cfg: &Cfg,
        b: usize,
        plan: &Wave64Plan,
        lane_regs: &HashMap<u8, LaneReg>,
        uniform_rfl: &HashSet<usize>,
        local_ballots: &HashSet<usize>,
        left_out: &HashSet<usize>,
        max_slots: usize,
        deferred_sgpr: &mut [bool; 128],
        written_before: &mut [bool; 128],
        entries: &mut Vec<(usize, u8)>,
    ) -> bool {
        let blk = &cfg.blocks[b];
        for inst in &blk.insts {
            let Some(name) = inst.name() else {
                return false;
            };
            if name == "s_barrier" && !left_out.contains(&inst.offset) {
                return false;
            }
            if plan.needs_lds_sync && classify_lds_op(inst, true) != LdsOp::None {
                return false;
            }
            let fields = inst.fields(true);
            if plan.active {
                if is_ballot_producer(name)
                    && !local_ballots.contains(&inst.offset)
                    && !is_scalar_uniform_vcmp(&fields, name)
                {
                    return false;
                }
                if matches!(name, "ds_append" | "ds_consume") {
                    return false;
                }
                if name == "v_readlane_b32" {
                    let is_pure = if let Fields::Valu(v) = &fields
                        && let Operand::Vector { reg, .. } = v.src[0]
                        && super::execflow::const_lane(&v.src[1], true).is_some()
                    {
                        lane_regs.get(&reg).is_some_and(|lr| lr.pure)
                    } else {
                        false
                    };
                    if !is_pure {
                        return false;
                    }
                }
            }
            let mut r = [false; 128];
            let mut w = [false; 128];
            let _ = collect_liveness_rw(inst, &fields, name, true, &mut r, &mut w);
            for c in 0..128 {
                if r[c] && deferred_sgpr[c] {
                    return false;
                }
            }
            if plan.active && name == "v_readfirstlane_b32" && !uniform_rfl.contains(&inst.offset) {
                let Fields::Valu(v) = &fields else {
                    return false;
                };
                let Some(Operand::Scalar { code, .. }) = v.dst else {
                    return false;
                };
                let c = usize::from(code);
                if c >= 106 || deferred_sgpr[c] || written_before[c] || entries.len() >= max_slots {
                    return false;
                }
                deferred_sgpr[c] = true;
                entries.push((inst.offset, c as u8));
            } else {
                for c in 0..106 {
                    if w[c] {
                        if deferred_sgpr[c] {
                            return false;
                        }
                        written_before[c] = true;
                    }
                }
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_region(
        cfg: &Cfg,
        r: &Region,
        plan: &Wave64Plan,
        lane_regs: &HashMap<u8, LaneReg>,
        uniform_rfl: &HashSet<usize>,
        local_ballots: &HashSet<usize>,
        left_out: &HashSet<usize>,
        max_slots: usize,
        deferred_sgpr: &mut [bool; 128],
        written_before: &mut [bool; 128],
        entries: &mut Vec<(usize, u8)>,
    ) -> bool {
        match r {
            Region::Block(b) => visit_block(
                cfg,
                *b,
                plan,
                lane_regs,
                uniform_rfl,
                local_ballots,
                left_out,
                max_slots,
                deferred_sgpr,
                written_before,
                entries,
            ),
            Region::Seq(items) => items.iter().all(|it| {
                visit_region(
                    cfg,
                    it,
                    plan,
                    lane_regs,
                    uniform_rfl,
                    local_ballots,
                    left_out,
                    max_slots,
                    deferred_sgpr,
                    written_before,
                    entries,
                )
            }),
            Region::If {
                header,
                then_body,
                else_body,
                ..
            } => {
                if !visit_block(
                    cfg,
                    *header,
                    plan,
                    lane_regs,
                    uniform_rfl,
                    local_ballots,
                    left_out,
                    max_slots,
                    deferred_sgpr,
                    written_before,
                    entries,
                ) {
                    return false;
                }
                let mut t_def = *deferred_sgpr;
                let mut t_wb = *written_before;
                if !visit_region(
                    cfg,
                    then_body,
                    plan,
                    lane_regs,
                    uniform_rfl,
                    local_ballots,
                    left_out,
                    max_slots,
                    &mut t_def,
                    &mut t_wb,
                    entries,
                ) {
                    return false;
                }
                let mut e_def = *deferred_sgpr;
                let mut e_wb = *written_before;
                if let Some(eb) = else_body
                    && !visit_region(
                        cfg,
                        eb,
                        plan,
                        lane_regs,
                        uniform_rfl,
                        local_ballots,
                        left_out,
                        max_slots,
                        &mut e_def,
                        &mut e_wb,
                        entries,
                    )
                {
                    return false;
                }
                for c in 0..128 {
                    deferred_sgpr[c] = t_def[c] || e_def[c];
                    written_before[c] = t_wb[c] || e_wb[c];
                }
                true
            }
            _ => false,
        }
    }

    if visit_region(
        cfg,
        arm,
        plan,
        lane_regs,
        uniform_rfl,
        local_ballots,
        left_out,
        max_slots,
        &mut deferred_sgpr,
        &mut written_before,
        &mut entries,
    ) && !entries.is_empty()
    {
        Some(entries)
    } else {
        None
    }
}

impl<'a> LoweringCtx<'a> {
    fn w64_deferred_rfl_var(&mut self, stride: u32) -> u32 {
        if let Some(id) = self.w64.deferred_rfl_var {
            debug_assert!(self.w64.deferred_rfl_stride >= stride);
            return id;
        }
        let len = self.w64.plan.max_waves.saturating_mul(stride.max(1)).max(1);
        let id = self.w64_wg_array(len);
        self.w64.deferred_rfl_var = Some(id);
        self.w64.deferred_rfl_stride = stride.max(1);
        id
    }

    /// Deferred post-merge `v_readfirstlane_b32`: writes lane `first_lane(EXEC)`'s `src0` to LDS
    /// without issuing a barrier; the barrier and cross-half reload happen at the uniform `If` merge.
    pub(crate) fn w64_readfirstlane_deferred(&mut self, inst_offset: usize, src0: u32) -> Option<u32> {
        let (var, stride, slot) = {
            let def = self.w64_deferred_rfl.as_ref()?;
            let &slot = def.slots.get(&inst_offset)?;
            (def.var, def.stride, slot)
        };
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);
        let lo = self.read_sgpr(126);
        let hi = self.read_sgpr(127);
        let (first_lane, any) = self.w64_first_active_lane(lo, hi);
        let v_lane = self.w64_lane_id();
        let v_wave = self.w64_wave_id();
        let stride_c = self.b.const_u32(stride);
        let slot_c = self.b.const_u32(slot);
        let base = self.b.emit_res(OP_I_MUL, u32_ty, &[v_wave, stride_c]);
        let idx = self.b.emit_res(OP_I_ADD, u32_ty, &[base, slot_c]);
        let is_first = self.b.emit_res(OP_I_EQUAL, bool_ty, &[v_lane, first_lane]);
        let do_write = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_first, any]);
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(do_write, then_lbl, merge_lbl);
        self.b.label(then_lbl);
        let p = self.b.access_chain(ptr_ty, var, &[idx]);
        self.b.store_workgroup(p, src0);
        self.b.branch(merge_lbl);
        self.b.label(merge_lbl);
        Some(src0)
    }

    pub(crate) fn plan_uniform_w64_mesh(&self) -> Option<UniformW64Plan> {
        let refuse = |why: &'static str| uniform_w64_census(|c| c.refused = why);
        if !self.w64.plan.coop_barrier
            || self.opts.target.wave64 != Wave64::Paired
            || !matches!(self.opts.stage, ShaderStage::Mesh | ShaderStage::Amplification)
            || self.harness.is_some()
            || self.w64.plan.needs_lds_sync
        {
            refuse(if self.w64.plan.needs_lds_sync {
                "needs_lds_sync"
            } else {
                "not a paired-wave64 mesh/task coop_barrier program"
            });
            return None;
        }
        let Ok(root_region) = self.cfg.structure() else {
            refuse("no structured region tree");
            return None;
        };
        let items: Vec<Region> = match root_region {
            Region::Seq(v) => v,
            other => vec![other],
        };
        if items.is_empty() {
            refuse("empty region list");
            return None;
        }
        let block_yields = compute_block_yields(
            self.cfg,
            &self.w64.plan,
            &self.lane_regs,
            &self.w64.uniform_readfirstlanes,
            &self.w64.local_ballots,
            &self.barriers_left_out,
        );
        let local_meta = self.w64.active().then(|| {
            CoopLocalMeta::new(self.cfg, self.w64.plan, &self.lane_regs)
        });
        let no_live = [false; 128];
        let root_cont_live = local_meta
            .as_ref()
            .map(|m| (&no_live, false, m.no_lanes_live.as_slice()));
        // Reuse the 6 u32s (24 bytes) already reserved for `coop_mask_var`.
        let max_deferred = (6 / self.w64.plan.max_waves.max(1)).max(1) as usize;

        let mut steps = Vec::new();
        let mut max_deferred_slots = 0u32;
        let mut i = 0usize;
        while i < items.len() {
            let is_last = i + 1 == items.len();
            let next_live = items[i + 1..]
                .iter()
                .find(|r| !region_is_empty(r))
                .map_or(root_cont_live, |next_r| match next_r {
                    Region::Return => local_meta.as_ref().map(|meta| {
                        (
                            &no_live,
                            false,
                            meta.no_lanes_live.as_slice(),
                        )
                    }),
                    _ => local_meta.as_ref().and_then(|meta| {
                        region_entry_block(next_r).map(|b| {
                            (
                                &meta.live_in[b],
                                meta.scc_live_in[b],
                                meta.lane_live_in[b].as_slice(),
                            )
                        })
                    }),
                });

            if items[i..].iter().any(|r| region_has_yield(r, &block_yields))
                && let Some(meta) = local_meta.as_ref()
                && let Some((len, half_meta)) = meta
                    .env(
                        self.cfg,
                        &self.lane_regs,
                        &self.w64.uniform_readfirstlanes,
                        &self.exec_in,
                    )
                    .find_local_half_prefix(&items[i..], &block_yields, root_cont_live)
            {
                steps.push(UniformStep::LocalHalf {
                    start: i,
                    len,
                    meta: half_meta,
                });
                i += len;
                continue;
            }

            if region_is_coop_inlineable(&items[i], &block_yields, 0) {
                steps.push(UniformStep::Plain(i));
                i += 1;
                continue;
            }

            if matches!(items[i], Region::Block(_))
                || (is_last && matches!(items[i], Region::End(_) | Region::Return))
            {
                steps.push(UniformStep::TopBlock(i));
                i += 1;
                continue;
            }

            if let Region::If {
                cond_op,
                then_body,
                else_body,
                ..
            } = &items[i]
            {
                let then_no_exit = region_has_no_exits(then_body, 0);
                let else_no_exit = else_body
                    .as_deref()
                    .is_none_or(|e| region_has_no_exits(e, 0));
                if then_no_exit && else_no_exit {
                    let classify_arm = |arm: &Region| -> Option<Option<LocalHalfMeta>> {
                        if region_is_coop_inlineable(arm, &block_yields, 0) {
                            return Some(None);
                        }
                        let meta = local_meta.as_ref()?;
                        let (_, hm) = meta
                            .env(
                                self.cfg,
                                &self.lane_regs,
                                &self.w64.uniform_readfirstlanes,
                                &self.exec_in,
                            )
                            .find_local_half_prefix(
                                std::slice::from_ref(arm),
                                &block_yields,
                                next_live,
                            )?;
                        Some(Some(hm))
                    };
                    if let Some(then_local) = classify_arm(then_body) {
                        let else_ok = match else_body.as_deref() {
                            None => Some(None),
                            Some(eb) => classify_arm(eb),
                        };
                        if let Some(else_local) = else_ok {
                            steps.push(UniformStep::TopIf {
                                idx: i,
                                then_local,
                                else_local,
                            });
                            i += 1;
                            continue;
                        }
                    }

                    if let Some(else_r) = else_body.as_deref()
                        && matches!(*cond_op, "s_cbranch_scc0" | "s_cbranch_scc1")
                        && let Some((t_pre, t_post_opt)) =
                            split_region_at_single_barrier(self.cfg, then_body, &self.barriers_left_out)
                        && let Some((e_pre, e_post_opt)) =
                            split_region_at_single_barrier(self.cfg, else_r, &self.barriers_left_out)
                        && t_pre
                            .as_ref()
                            .is_none_or(|r| region_is_coop_inlineable(r, &block_yields, 0))
                        && e_pre
                            .as_ref()
                            .is_none_or(|r| region_is_coop_inlineable(r, &block_yields, 0))
                    {
                        let classify_post = |post_opt: Option<Region>| -> Option<UniformPostArm> {
                            match post_opt {
                                None => Some(UniformPostArm::Plain(None)),
                                Some(r) if region_is_coop_inlineable(&r, &block_yields, 0) => {
                                    Some(UniformPostArm::Plain(Some(r)))
                                }
                                Some(r) => {
                                    let entries = analyze_deferred_rfl_arm(
                                        self.cfg,
                                        &r,
                                        &self.w64.plan,
                                        &self.lane_regs,
                                        &self.w64.uniform_readfirstlanes,
                                        &self.w64.local_ballots,
                                        &self.barriers_left_out,
                                        max_deferred,
                                    )?;
                                    Some(UniformPostArm::DeferredRfl { region: r, entries })
                                }
                            }
                        };
                        if let (Some(t_post), Some(e_post)) =
                            (classify_post(t_post_opt), classify_post(e_post_opt))
                        {
                            let t_def = match &t_post {
                                UniformPostArm::DeferredRfl { entries, .. } => entries.len(),
                                UniformPostArm::Plain(_) => 0,
                            };
                            let e_def = match &e_post {
                                UniformPostArm::DeferredRfl { entries, .. } => entries.len(),
                                UniformPostArm::Plain(_) => 0,
                            };
                            if t_def == 0 || e_def == 0 {
                                max_deferred_slots = max_deferred_slots.max((t_def + e_def) as u32);
                                steps.push(UniformStep::SplitBarrierIf {
                                    idx: i,
                                    t_pre,
                                    e_pre,
                                    t_post,
                                    e_post,
                                });
                                i += 1;
                                continue;
                            }
                        }
                    }
                }
            }

            if let Region::If {
                then_body,
                else_body,
                ..
            } = &items[i]
                && region_has_no_exits(&items[i], 0)
                && !region_has_active_barrier(self.cfg, then_body, &self.barriers_left_out)
                && else_body
                    .as_deref()
                    .is_none_or(|e| !region_has_active_barrier(self.cfg, e, &self.barriers_left_out))
                && let Some(then_nodes) = self.plan_hoisted_arm(
                    then_body,
                    &block_yields,
                    local_meta.as_ref(),
                    next_live,
                    false,
                )
            {
                let else_nodes = match else_body.as_deref() {
                    None => Some(None),
                    Some(e) => self
                        .plan_hoisted_arm(e, &block_yields, local_meta.as_ref(), next_live, false)
                        .map(Some),
                };
                if let Some(else_nodes) = else_nodes {
                    steps.push(UniformStep::HoistedYieldIf {
                        idx: i,
                        then_nodes,
                        else_nodes,
                    });
                    i += 1;
                    continue;
                }
            }

            uniform_w64_census(|c| {
                let yields = |r: &Region, out: &mut Vec<(usize, &'static str)>| {
                    region_visit_blocks(r, &mut |b| {
                        for inst in &self.cfg.blocks[b].insts {
                            if let Some(why) = inst_yield_reason(
                                inst,
                                &self.w64.plan,
                                &self.lane_regs,
                                &self.w64.uniform_readfirstlanes,
                                &self.w64.local_ballots,
                                &self.barriers_left_out,
                            ) {
                                out.push((inst.offset, why));
                            }
                        }
                    });
                };
                c.refused = match &items[i] {
                    Region::If {
                        cond_op,
                        then_body,
                        else_body,
                        ..
                    } => {
                        c.refused_cond = cond_op;
                        yields(then_body, &mut c.refused_arm_yields);
                        if let Some(e) = else_body.as_deref() {
                            yields(e, &mut c.refused_arm_yields);
                        }
                        let mut shape: std::collections::BTreeMap<String, usize> = Default::default();
                        fn walk(
                            r: &Region,
                            depth: u32,
                            in_loop: bool,
                            by: &[bool],
                            shape: &mut std::collections::BTreeMap<String, usize>,
                        ) {
                            let mut hit = |b: usize, d: u32| {
                                if by[b] {
                                    let k = if in_loop { "loop".to_string() } else if d == 0 { "top".to_string() } else { format!("if{d}") };
                                    *shape.entry(k).or_default() += 1;
                                }
                            };
                            match r {
                                Region::Block(b) | Region::End(b) => hit(*b, depth),
                                Region::Seq(v) | Region::Dispatch(v) => v.iter().for_each(|x| walk(x, depth, in_loop, by, shape)),
                                Region::If { header, then_body, else_body, .. } => {
                                    hit(*header, depth);
                                    walk(then_body, depth + 1, in_loop, by, shape);
                                    if let Some(e) = else_body.as_deref() {
                                        walk(e, depth + 1, in_loop, by, shape);
                                    }
                                }
                                Region::Loop(body) => walk(body, depth, true, by, shape),
                                _ => {}
                            }
                        }
                        walk(then_body, 0, false, &block_yields, &mut shape);
                        if let Some(e) = else_body.as_deref() {
                            walk(e, 0, false, &block_yields, &mut shape);
                        }
                        c.refused_arm_shape = shape.iter().map(|(k, n)| format!("{k}:{n}")).collect::<Vec<_>>().join(",");
                        let barrier_in_arm = c.refused_arm_yields.iter().any(|y| y.1 == "s_barrier");
                        if !region_has_no_exits(&items[i], 0) {
                            "top-level If with an exit in an arm"
                        } else if barrier_in_arm {
                            "top-level If with an s_barrier in an arm, not a balanced split"
                        } else {
                            "top-level If with a cross-half yield in an arm, neither half-local nor hoistable"
                        }
                    }
                    Region::Loop(_) => "top-level Loop with a yield inside",
                    Region::Dispatch(_) => "top-level Dispatch region",
                    Region::End(_) | Region::Return => "End/Return before the last item",
                    _ => "other top-level region with a yield",
                };
            });
            return None;
        }

        // Hoisted loops keep one u32 per wave in LDS; with the deferred-RFL slots it must fit in
        // the 6 u32s `coop_barrier` reserves (`reserved_lds_bytes`), which this plan does not
        // otherwise use.
        let max_hoist_loop_depth = steps
            .iter()
            .map(|st| match st {
                UniformStep::HoistedYieldIf {
                    then_nodes,
                    else_nodes,
                    ..
                } => {
                    let t = then_nodes
                        .iter()
                        .map(HoistNode::max_loop_depth)
                        .max()
                        .unwrap_or(0);
                    let e = else_nodes
                        .as_ref()
                        .and_then(|e| e.iter().map(HoistNode::max_loop_depth).max())
                        .unwrap_or(0);
                    t.max(e)
                }
                _ => 0,
            })
            .max()
            .unwrap_or(0);
        let waves = self.w64.plan.max_waves.max(1);
        if max_hoist_loop_depth > 0 && waves * (max_hoist_loop_depth + max_deferred_slots) > 6 {
            refuse("hoisted loop flags do not fit the reserved LDS");
            return None;
        }

        Some(UniformW64Plan {
            items,
            steps,
            max_deferred_slots,
        })
    }

    fn plan_hoisted_arm<'m>(
        &'m self,
        region: &Region,
        block_yields: &[bool],
        local_meta: Option<&'m CoopLocalMeta>,
        cont_live: Option<(&'m [bool; 128], bool, &'m [bool])>,
        in_loop: bool,
    ) -> Option<Vec<HoistNode>> {
        if region_is_coop_inlineable(region, block_yields, 0) {
            return Some(vec![HoistNode::Inline(region.clone())]);
        }
        let env = |meta: &'m CoopLocalMeta| -> CoopLocalEnv<'m> {
            meta.env(
                self.cfg,
                &self.lane_regs,
                &self.w64.uniform_readfirstlanes,
                &self.exec_in,
            )
        };
        if !matches!(region, Region::Seq(_))
            && let Some(meta) = local_meta
            && let Some((_, half_meta)) = env(meta).find_local_half_prefix(
                std::slice::from_ref(region),
                block_yields,
                cont_live,
            )
        {
            return Some(vec![HoistNode::LocalHalf(vec![region.clone()], half_meta)]);
        }
        match region {
            Region::Block(b) => Some(vec![HoistNode::Block(*b)]),
            Region::Seq(items) => {
                let mut nodes = Vec::new();
                let mut i = 0usize;
                while i < items.len() {
                    let next_live = items[i + 1..]
                        .iter()
                        .find(|r| !region_is_empty(r))
                        .map_or(cont_live, |next_r| match next_r {
                            Region::Return => local_meta.map(|meta| {
                                (
                                    &[false; 128] as &[bool; 128],
                                    false,
                                    meta.no_lanes_live.as_slice(),
                                )
                            }),
                            _ => local_meta.and_then(|meta| {
                                region_entry_block(next_r).map(|b| {
                                    (
                                        &meta.live_in[b],
                                        meta.scc_live_in[b],
                                        meta.lane_live_in[b].as_slice(),
                                    )
                                })
                            }),
                        });
                    if items[i..].iter().any(|r| region_has_yield(r, block_yields))
                        && let Some(meta) = local_meta
                        && let Some((len, half_meta)) =
                            env(meta).find_local_half_prefix(&items[i..], block_yields, cont_live)
                    {
                        nodes.push(HoistNode::LocalHalf(items[i..i + len].to_vec(), half_meta));
                        i += len;
                        continue;
                    }
                    nodes.extend(self.plan_hoisted_arm(
                        &items[i],
                        block_yields,
                        local_meta,
                        next_live,
                        in_loop,
                    )?);
                    i += 1;
                }
                Some(nodes)
            }
            Region::If {
                header,
                cond_op,
                then_body,
                else_body,
            } => {
                let then_nodes =
                    self.plan_hoisted_arm(then_body, block_yields, local_meta, cont_live, in_loop)?;
                let else_nodes = match else_body.as_deref() {
                    None => None,
                    Some(e) => Some(self.plan_hoisted_arm(
                        e,
                        block_yields,
                        local_meta,
                        cont_live,
                        in_loop,
                    )?),
                };
                Some(vec![HoistNode::If {
                    header: *header,
                    cond_op,
                    then_nodes,
                    else_nodes,
                }])
            }
            Region::Loop(body) => {
                let body_live = local_meta.and_then(|meta| {
                    region_entry_block(body).map(|b| {
                        (
                            &meta.live_in[b],
                            meta.scc_live_in[b],
                            meta.lane_live_in[b].as_slice(),
                        )
                    })
                });
                let nodes = self.plan_hoisted_arm(body, block_yields, local_meta, body_live, true)?;
                Some(vec![HoistNode::Loop(nodes)])
            }
            Region::Break if in_loop => Some(vec![HoistNode::Break]),
            Region::Continue if in_loop => Some(vec![HoistNode::Continue]),
            Region::Exit(k) if in_loop => Some(vec![HoistNode::Exit(*k)]),
            Region::Dispatch(arms) => {
                let mut planned = Vec::with_capacity(arms.len());
                for arm in arms {
                    planned.push(self.plan_hoisted_arm(
                        arm,
                        block_yields,
                        local_meta,
                        cont_live,
                        in_loop,
                    )?);
                }
                Some(vec![HoistNode::Dispatch(planned)])
            }
            Region::End(_)
            | Region::Return
            | Region::Break
            | Region::Continue
            | Region::Exit(_) => None,
        }
    }

    pub(crate) fn w64_hoist_yield(&mut self, vals: &[u32]) -> Vec<u32> {
        assert_eq!(
            self.coop_inline_depth, 0,
            "hoisted yield inside an inline yield-free region"
        );
        assert!(!self.in_region, "hoisted yield inside a divergent EXEC region");
        self.close_fused_group();
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let mut hoist = self.w64_hoist.take().expect("w64_hoist_yield requires a hoisted arm");
        while hoist.tmp_vars.len() < vals.len() {
            hoist.tmp_vars.push(self.b.local_var(u32_ty));
        }
        for (&v, &t) in vals.iter().zip(hoist.tmp_vars.iter()) {
            self.b.store(t, v);
        }
        for level in hoist.levels.iter().rev() {
            self.b.branch(level.merge);
            self.b.label(level.merge);
        }
        self.w64_lds_written = false;
        self.w64_lds_read = false;
        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sem_ar = self
            .b
            .const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
        self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem_ar]);
        for level in hoist.levels.iter_mut() {
            let mut p = self.b.load(bool_ty, level.var);
            if level.negate {
                p = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[p]);
            }
            let then_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(p, then_lbl, merge_lbl);
            self.b.label(then_lbl);
            level.merge = merge_lbl;
        }
        hoist.yields += 1;
        let out = hoist.tmp_vars[..vals.len()]
            .iter()
            .map(|&t| self.b.load(u32_ty, t))
            .collect();
        self.w64_hoist = Some(hoist);
        self.invalidate_cache();
        out
    }

    fn lower_hoisted_level(
        &mut self,
        var: u32,
        negate: bool,
        nodes: &[HoistNode],
    ) -> Result<(), SpirvError> {
        let bool_ty = self.b.ty_bool();
        let mut p = self.b.load(bool_ty, var);
        if negate {
            p = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[p]);
        }
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(p, then_lbl, merge_lbl);
        self.b.label(then_lbl);
        self.invalidate_cache();
        self.w64_hoist
            .as_mut()
            .expect("hoisted arm")
            .levels
            .push(HoistLevel {
                var,
                negate,
                merge: merge_lbl,
            });
        let res = self.lower_hoisted_nodes(nodes);
        let level = self
            .w64_hoist
            .as_mut()
            .expect("hoisted arm")
            .levels
            .pop()
            .expect("hoisted level");
        res?;
        self.b.branch(level.merge);
        self.b.label(level.merge);
        self.invalidate_cache();
        Ok(())
    }

    fn lower_hoisted_if(
        &mut self,
        header: usize,
        cond_op: &str,
        then_nodes: &[HoistNode],
        else_nodes: Option<&[HoistNode]>,
    ) -> Result<(), SpirvError> {
        let var = self.lower_hoisted_if_header(header, cond_op)?;
        self.lower_hoisted_level(var, false, then_nodes)?;
        if let Some(e) = else_nodes {
            self.lower_hoisted_level(var, true, e)?;
        }
        Ok(())
    }

    fn lower_hoisted_if_header(&mut self, header: usize, cond_op: &str) -> Result<u32, SpirvError> {
        self.lower_block_body(&self.cfg.blocks[header])?;
        let cond = self.eval_branch_cond_in_block(cond_op, Some(header));
        let bool_ty = self.b.ty_bool();
        // Initialized so a hoisted loop's entry predicate (an AND over the open levels) never
        // reads an undefined value.
        let f = self.b.const_bool(false);
        let var = self.b.local_var_init(bool_ty, f);
        self.b.store(var, cond);
        Ok(var)
    }

    fn w64_hoist_resplit(&mut self) {
        let bool_ty = self.b.ty_bool();
        let mut hoist = self.w64_hoist.take().expect("hoisted arm");
        for level in hoist.levels.iter().rev() {
            self.b.branch(level.merge);
            self.b.label(level.merge);
        }
        for level in hoist.levels.iter_mut() {
            let mut p = self.b.load(bool_ty, level.var);
            if level.negate {
                p = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[p]);
            }
            let then_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(p, then_lbl, merge_lbl);
            self.b.label(then_lbl);
            level.merge = merge_lbl;
        }
        self.w64_hoist = Some(hoist);
        self.invalidate_cache();
    }

    fn lower_hoisted_loop(&mut self, body: &[HoistNode]) -> Result<(), SpirvError> {
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        let c_false = self.b.const_bool(false);
        let c_true = self.b.const_bool(true);
        let c0 = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sem_ar = self
            .b
            .const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
        let waves = self.w64.plan.max_waves.max(1);
        // One slot array per nesting depth: every wave reads an inner loop's slots after its
        // last barrier, and a fast wave can reach the outer loop's write before a slow wave has
        // read them (no barrier in between when the outer body yielded earlier).
        let depth = self.w64_hoist.as_ref().map_or(0, |h| h.loops.len());
        while self.w64_hoist_flags.len() <= depth {
            let v = self.w64_wg_array(waves);
            self.w64_hoist_flags.push(v);
        }
        let flags = self.w64_hoist_flags[depth];
        let ptr_wg_u32 = self.b.ty_ptr(SC_WORKGROUP, u32_ty);

        let mut hoist = self.w64_hoist.take().expect("hoisted arm");
        for level in hoist.levels.iter().rev() {
            self.b.branch(level.merge);
            self.b.label(level.merge);
        }
        let mut entry = c_true;
        for level in &hoist.levels {
            let mut p = self.b.load(bool_ty, level.var);
            if level.negate {
                p = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[p]);
            }
            entry = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[entry, p]);
        }
        let active = self.b.local_var_init(bool_ty, c_false);
        let run = self.b.local_var_init(bool_ty, c_false);
        self.b.store(active, entry);
        let outer_levels = std::mem::take(&mut hoist.levels);
        hoist.loops.push(HoistLoop { active, run });
        let yields_before = hoist.yields;
        self.w64_hoist = Some(hoist);
        self.invalidate_cache();

        let header = self.b.alloc_id();
        let body_lbl = self.b.alloc_id();
        let cont = self.b.alloc_id();
        let merge = self.b.alloc_id();
        self.b.branch(header);
        self.b.label(header);
        self.b.loop_merge(merge, cont);
        self.b.branch(body_lbl);
        self.b.label(body_lbl);
        self.loops.push((merge, cont, false));
        let a = self.b.load(bool_ty, active);
        self.b.store(run, a);
        let res = self.lower_hoisted_level(run, false, body);
        if res.is_err() {
            self.loops.pop();
        }
        res?;

        let mut hoist = self.w64_hoist.take().expect("hoisted arm");
        let emitted_barrier = hoist.yields != yields_before;
        hoist.loops.pop();
        hoist.levels = outer_levels;
        self.w64_hoist = Some(hoist);
        if !emitted_barrier {
            self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem_ar]);
        }
        let v_lane = self.w64_lane_id();
        let is_first = self.b.emit_res(OP_I_EQUAL, bool_ty, &[v_lane, c0]);
        let w_then = self.b.alloc_id();
        let w_merge = self.b.alloc_id();
        self.b.selection_merge(w_merge);
        self.b.branch_cond(is_first, w_then, w_merge);
        self.b.label(w_then);
        let v_wave = self.w64_wave_id();
        let a = self.b.load(bool_ty, active);
        let bit = self.b.select(u32_ty, a, c1, c0);
        let p = self.b.access_chain(ptr_wg_u32, flags, &[v_wave]);
        self.b.store_workgroup(p, bit);
        self.b.branch(w_merge);
        self.b.label(w_merge);
        self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem_ar]);
        let mut any = c_false;
        for w in 0..waves {
            let wc = self.b.const_u32(w);
            let p = self.b.access_chain(ptr_wg_u32, flags, &[wc]);
            let v = self.b.load_workgroup(u32_ty, p);
            let nz = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[v, c0]);
            any = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[any, nz]);
        }
        self.loops.pop();
        self.b.branch_cond(any, cont, merge);
        self.b.label(cont);
        self.b.branch(header);
        self.b.label(merge);

        let mut hoist = self.w64_hoist.take().expect("hoisted arm");
        for level in hoist.levels.iter_mut() {
            let mut p = self.b.load(bool_ty, level.var);
            if level.negate {
                p = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[p]);
            }
            let then_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(p, then_lbl, merge_lbl);
            self.b.label(then_lbl);
            level.merge = merge_lbl;
        }
        self.w64_hoist = Some(hoist);
        self.invalidate_cache();
        Ok(())
    }

    fn lower_hoisted_nodes(&mut self, nodes: &[HoistNode]) -> Result<(), SpirvError> {
        for (k, node) in nodes.iter().enumerate() {
            self.lower_hoisted_node(node)?;
            if node.escapes() && k + 1 < nodes.len() {
                self.w64_hoist_resplit();
            }
        }
        Ok(())
    }

    fn lower_hoisted_node(&mut self, node: &HoistNode) -> Result<(), SpirvError> {
        {
            match node {
                HoistNode::Inline(r) => {
                    self.coop_inline_depth += 1;
                    let res = self.lower_region(r);
                    self.coop_inline_depth -= 1;
                    if res? {
                        return Err(SpirvError::Lowering("exit inside a hoisted Wave64 arm".into()));
                    }
                }
                HoistNode::LocalHalf(items, meta) => {
                    let prev_half = self.w64_local_half;
                    let prev_scc = std::mem::replace(&mut self.w64_local_scc64, meta.scc64.clone());
                    let prev_gwf = std::mem::replace(
                        &mut self.w64_guarded_waterfalls,
                        meta.guarded_waterfalls.clone(),
                    );
                    let prev_vcc = std::mem::replace(
                        &mut self.w64_local_vcc_branches,
                        meta.local_vcc_branches.clone(),
                    );
                    self.w64_local_half = true;
                    self.coop_inline_depth += 1;
                    let mut res = Ok(false);
                    for item in items {
                        res = self.lower_region(item);
                        if !matches!(res, Ok(false)) {
                            break;
                        }
                    }
                    self.coop_inline_depth -= 1;
                    self.w64_local_half = prev_half;
                    self.w64_local_scc64 = prev_scc;
                    self.w64_guarded_waterfalls = prev_gwf;
                    self.w64_local_vcc_branches = prev_vcc;
                    if res? {
                        return Err(SpirvError::Lowering("exit inside a hoisted Wave64 arm".into()));
                    }
                }
                HoistNode::Block(b) => self.lower_block_body(&self.cfg.blocks[*b])?,
                HoistNode::If {
                    header,
                    cond_op,
                    then_nodes,
                    else_nodes,
                } => self.lower_hoisted_if(*header, cond_op, then_nodes, else_nodes.as_deref())?,
                HoistNode::Loop(body) => self.lower_hoisted_loop(body)?,
                HoistNode::Break | HoistNode::Continue | HoistNode::Exit(_) => {
                    if let HoistNode::Exit(k) = node {
                        let var = self.exit_var();
                        let v = self.b.const_u32(*k);
                        self.b.store(var, v);
                    }
                    let hoist = self.w64_hoist.as_ref().expect("hoisted arm");
                    let lp = hoist.loops.last().ok_or_else(|| {
                        SpirvError::Lowering("hoisted break outside a hoisted loop".into())
                    })?;
                    let (active, run) = (lp.active, lp.run);
                    let c_false = self.b.const_bool(false);
                    if matches!(node, HoistNode::Break | HoistNode::Exit(_)) {
                        self.b.store(active, c_false);
                    }
                    self.b.store(run, c_false);
                }
                HoistNode::Dispatch(arms) => {
                    if !arms.is_empty() {
                        let var = self.exit_var();
                        let u32_ty = self.b.ty_u32();
                        let bool_ty = self.b.ty_bool();
                        let sel = self.b.load(u32_ty, var);
                        let f = self.b.const_bool(false);
                        let last = arms.len() - 1;
                        let mut pred_vars = Vec::with_capacity(arms.len());
                        for (k, arm) in arms.iter().enumerate() {
                            if arm.is_empty() {
                                pred_vars.push(None);
                                continue;
                            }
                            let pv = self.b.local_var_init(bool_ty, f);
                            let kc = self.b.const_u32(k as u32);
                            let cond = if k == last {
                                self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[sel, kc])
                            } else {
                                self.b.emit_res(OP_I_EQUAL, bool_ty, &[sel, kc])
                            };
                            self.b.store(pv, cond);
                            pred_vars.push(Some(pv));
                        }
                        for (pv, arm) in pred_vars.into_iter().zip(arms.iter()) {
                            if let Some(pv) = pv {
                                self.lower_hoisted_level(pv, false, arm)?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn lower_uniform_w64_mesh(
        &mut self,
        plan: &UniformW64Plan,
    ) -> Result<(), SpirvError> {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let ptr_wg_u32 = self.b.ty_ptr(SC_WORKGROUP, u32_ty);
        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sem_ar = self
            .b
            .const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
        let c0 = self.b.const_u32(0);

        // Non-NGG Mesh shaders may issue `s_sendmsg(GS_ALLOC_REQ)` from a single wave inside a
        // divergent branch. Emit `OpSetMeshOutputsEXT` uniformly at entry and default-cull all
        // primitives so only exported primitives are rasterized.
        self.init_mesh_outputs_uniform();

        let mut ended = false;
        for step in &plan.steps {
            match step {
                UniformStep::LocalHalf { start, len, meta } => {
                    let prev_half = self.w64_local_half;
                    let prev_scc =
                        std::mem::replace(&mut self.w64_local_scc64, meta.scc64.clone());
                    let prev_gwf = std::mem::replace(
                        &mut self.w64_guarded_waterfalls,
                        meta.guarded_waterfalls.clone(),
                    );
                    let prev_vcc = std::mem::replace(
                        &mut self.w64_local_vcc_branches,
                        meta.local_vcc_branches.clone(),
                    );
                    self.w64_local_half = true;
                    let mut res = Ok(());
                    for item in &plan.items[*start..*start + *len] {
                        match self.lower_region(item) {
                            Ok(e) => {
                                if e {
                                    ended = true;
                                    break;
                                }
                            }
                            Err(err) => {
                                res = Err(err);
                                break;
                            }
                        }
                    }
                    self.w64_local_half = prev_half;
                    self.w64_local_scc64 = prev_scc;
                    self.w64_guarded_waterfalls = prev_gwf;
                    self.w64_local_vcc_branches = prev_vcc;
                    res?;
                    if ended {
                        break;
                    }
                }
                UniformStep::Plain(idx) | UniformStep::TopBlock(idx) => {
                    if self.lower_region(&plan.items[*idx])? {
                        ended = true;
                        break;
                    }
                }
                UniformStep::TopIf {
                    idx,
                    then_local,
                    else_local,
                } => {
                    let Region::If {
                        header,
                        cond_op,
                        then_body,
                        else_body,
                    } = &plan.items[*idx]
                    else {
                        unreachable!();
                    };
                    self.lower_block_body(&self.cfg.blocks[*header])?;
                    let cond = self.eval_branch_cond_in_block(cond_op, Some(*header));
                    let merge_lbl = self.b.alloc_id();
                    let then_lbl = self.b.alloc_id();
                    let lower_arm =
                        |ctx: &mut Self, arm: &Region, hm: &Option<LocalHalfMeta>| -> Result<bool, SpirvError> {
                            if let Some(m) = hm {
                                let ph = ctx.w64_local_half;
                                let ps = std::mem::replace(&mut ctx.w64_local_scc64, m.scc64.clone());
                                let pg = std::mem::replace(
                                    &mut ctx.w64_guarded_waterfalls,
                                    m.guarded_waterfalls.clone(),
                                );
                                let pv = std::mem::replace(
                                    &mut ctx.w64_local_vcc_branches,
                                    m.local_vcc_branches.clone(),
                                );
                                ctx.w64_local_half = true;
                                let r = ctx.lower_region(arm);
                                ctx.w64_local_half = ph;
                                ctx.w64_local_scc64 = ps;
                                ctx.w64_guarded_waterfalls = pg;
                                ctx.w64_local_vcc_branches = pv;
                                r
                            } else {
                                ctx.lower_region(arm)
                            }
                        };
                    if let Some(else_r) = else_body.as_deref() {
                        let else_lbl = self.b.alloc_id();
                        self.b.selection_merge(merge_lbl);
                        self.b.branch_cond(cond, then_lbl, else_lbl);
                        self.b.label(then_lbl);
                        self.invalidate_cache();
                        if !lower_arm(self, then_body, then_local)? {
                            self.b.branch(merge_lbl);
                        }
                        self.b.label(else_lbl);
                        self.invalidate_cache();
                        if !lower_arm(self, else_r, else_local)? {
                            self.b.branch(merge_lbl);
                        }
                    } else {
                        self.b.selection_merge(merge_lbl);
                        self.b.branch_cond(cond, then_lbl, merge_lbl);
                        self.b.label(then_lbl);
                        self.invalidate_cache();
                        if !lower_arm(self, then_body, then_local)? {
                            self.b.branch(merge_lbl);
                        }
                    }
                    self.b.label(merge_lbl);
                    self.invalidate_cache();
                }
                UniformStep::HoistedYieldIf {
                    idx,
                    then_nodes,
                    else_nodes,
                } => {
                    let Region::If {
                        header, cond_op, ..
                    } = &plan.items[*idx]
                    else {
                        unreachable!();
                    };
                    // The header runs at top level like `TopIf`'s (its own yields, e.g. the
                    // `v_cmpx` ballot, are plain workgroup barriers there); the arms are hoisted.
                    debug_assert!(self.w64_hoist.is_none());
                    let var = self.lower_hoisted_if_header(*header, cond_op)?;
                    self.w64_hoist = Some(HoistCtx::default());
                    let mut res = self.lower_hoisted_level(var, false, then_nodes);
                    if res.is_ok()
                        && let Some(e) = else_nodes.as_deref()
                    {
                        res = self.lower_hoisted_level(var, true, e);
                    }
                    let hoist = self.w64_hoist.take().expect("hoisted arm");
                    res?;
                    uniform_w64_census(|c| {
                        c.hoisted_ifs += 1;
                        c.hoisted_yields += hoist.yields;
                    });
                }
                UniformStep::SplitBarrierIf {
                    idx,
                    t_pre,
                    e_pre,
                    t_post,
                    e_post,
                } => {
                    let Region::If {
                        header, cond_op, ..
                    } = &plan.items[*idx]
                    else {
                        unreachable!();
                    };
                    self.lower_block_body(&self.cfg.blocks[*header])?;
                    let cond = self.eval_branch_cond_in_block(cond_op, Some(*header));

                    let deferred_info: Option<(bool, &[(usize, u8)], u32, u32)> =
                        match (t_post, e_post) {
                            (UniformPostArm::DeferredRfl { entries, .. }, _) => {
                                let stride = plan.max_deferred_slots.max(1);
                                let var = self.w64_deferred_rfl_var(stride);
                                Some((true, entries.as_slice(), var, stride))
                            }
                            (_, UniformPostArm::DeferredRfl { entries, .. }) => {
                                let stride = plan.max_deferred_slots.max(1);
                                let var = self.w64_deferred_rfl_var(stride);
                                Some((false, entries.as_slice(), var, stride))
                            }
                            _ => None,
                        };

                    if t_pre.is_some() || e_pre.is_some() {
                        let pre_merge = self.b.alloc_id();
                        match (t_pre, e_pre) {
                            (Some(tp), Some(ep)) => {
                                let tl = self.b.alloc_id();
                                let el = self.b.alloc_id();
                                self.b.selection_merge(pre_merge);
                                self.b.branch_cond(cond, tl, el);
                                self.b.label(tl);
                                self.invalidate_cache();
                                self.lower_region(tp)?;
                                self.b.branch(pre_merge);
                                self.b.label(el);
                                self.invalidate_cache();
                                self.lower_region(ep)?;
                                self.b.branch(pre_merge);
                            }
                            (Some(tp), None) => {
                                let tl = self.b.alloc_id();
                                self.b.selection_merge(pre_merge);
                                self.b.branch_cond(cond, tl, pre_merge);
                                self.b.label(tl);
                                self.invalidate_cache();
                                self.lower_region(tp)?;
                                self.b.branch(pre_merge);
                            }
                            (None, Some(ep)) => {
                                let el = self.b.alloc_id();
                                self.b.selection_merge(pre_merge);
                                self.b.branch_cond(cond, pre_merge, el);
                                self.b.label(el);
                                self.invalidate_cache();
                                self.lower_region(ep)?;
                                self.b.branch(pre_merge);
                            }
                            (None, None) => unreachable!(),
                        }
                        self.b.label(pre_merge);
                        self.invalidate_cache();
                    }

                    // If either post-barrier arm defers `v_readfirstlane_b32`, seed LDS slots
                    // right before the hoisted barrier (after Phase 1 writes to `dst_sgpr`) so
                    // skipped post-barrier reads preserve prior values with zero extra barrier.
                    if let Some((_, entries, var, stride)) = deferred_info {
                        let v_lane = self.w64_lane_id();
                        let is_l0 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[v_lane, c0]);
                        let seed_then = self.b.alloc_id();
                        let seed_merge = self.b.alloc_id();
                        self.b.selection_merge(seed_merge);
                        self.b.branch_cond(is_l0, seed_then, seed_merge);
                        self.b.label(seed_then);
                        let v_wave = self.w64_wave_id();
                        let stride_c = self.b.const_u32(stride);
                        let base = self.b.emit_res(OP_I_MUL, u32_ty, &[v_wave, stride_c]);
                        for (k, &(_, dst_sgpr)) in entries.iter().enumerate() {
                            let old_val = self.read_sgpr(dst_sgpr);
                            let kc = self.b.const_u32(k as u32);
                            let idx_id = self.b.emit_res(OP_I_ADD, u32_ty, &[base, kc]);
                            let p = self.b.access_chain(ptr_wg_u32, var, &[idx_id]);
                            self.b.store_workgroup(p, old_val);
                        }
                        self.b.branch(seed_merge);
                        self.b.label(seed_merge);
                    }

                    self.w64_lds_written = false;
                    self.w64_lds_read = false;
                    self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem_ar]);
                    self.invalidate_cache();

                    let post_has_t = !matches!(t_post, UniformPostArm::Plain(None));
                    let post_has_e = !matches!(e_post, UniformPostArm::Plain(None));
                    let lower_post = |ctx: &mut Self, arm: &UniformPostArm| -> Result<(), SpirvError> {
                        match arm {
                            UniformPostArm::Plain(None) => Ok(()),
                            UniformPostArm::Plain(Some(r)) => {
                                ctx.lower_region(r)?;
                                Ok(())
                            }
                            UniformPostArm::DeferredRfl { region, entries } => {
                                let stride = plan.max_deferred_slots.max(1);
                                let var = ctx.w64_deferred_rfl_var(stride);
                                let slots: HashMap<usize, u32> = entries
                                    .iter()
                                    .enumerate()
                                    .map(|(k, &(off, _))| (off, k as u32))
                                    .collect();
                                let prev = ctx.w64_deferred_rfl.replace(DeferredRflCtx {
                                    var,
                                    stride,
                                    slots,
                                });
                                let res = ctx.lower_region(region);
                                ctx.w64_deferred_rfl = prev;
                                res?;
                                Ok(())
                            }
                        }
                    };
                    if post_has_t || post_has_e {
                        let post_merge = self.b.alloc_id();
                        match (post_has_t, post_has_e) {
                            (true, true) => {
                                let tl = self.b.alloc_id();
                                let el = self.b.alloc_id();
                                self.b.selection_merge(post_merge);
                                self.b.branch_cond(cond, tl, el);
                                self.b.label(tl);
                                self.invalidate_cache();
                                lower_post(self, t_post)?;
                                self.b.branch(post_merge);
                                self.b.label(el);
                                self.invalidate_cache();
                                lower_post(self, e_post)?;
                                self.b.branch(post_merge);
                            }
                            (true, false) => {
                                let tl = self.b.alloc_id();
                                self.b.selection_merge(post_merge);
                                self.b.branch_cond(cond, tl, post_merge);
                                self.b.label(tl);
                                self.invalidate_cache();
                                lower_post(self, t_post)?;
                                self.b.branch(post_merge);
                            }
                            (false, true) => {
                                let el = self.b.alloc_id();
                                self.b.selection_merge(post_merge);
                                self.b.branch_cond(cond, post_merge, el);
                                self.b.label(el);
                                self.invalidate_cache();
                                lower_post(self, e_post)?;
                                self.b.branch(post_merge);
                            }
                            (false, false) => unreachable!(),
                        }
                        self.b.label(post_merge);
                        self.invalidate_cache();
                    }

                    if let Some((on_then, entries, var, stride)) = deferred_info {
                        self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem_ar]);
                        self.invalidate_cache();
                        let take_arm = if on_then {
                            cond
                        } else {
                            self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[cond])
                        };
                        let rd_then = self.b.alloc_id();
                        let rd_merge = self.b.alloc_id();
                        self.b.selection_merge(rd_merge);
                        self.b.branch_cond(take_arm, rd_then, rd_merge);
                        self.b.label(rd_then);
                        self.invalidate_cache();
                        let v_wave = self.w64_wave_id();
                        let stride_c = self.b.const_u32(stride);
                        let base = self.b.emit_res(OP_I_MUL, u32_ty, &[v_wave, stride_c]);
                        for (k, &(_, dst_sgpr)) in entries.iter().enumerate() {
                            let kc = self.b.const_u32(k as u32);
                            let idx_id = self.b.emit_res(OP_I_ADD, u32_ty, &[base, kc]);
                            let p = self.b.access_chain(ptr_wg_u32, var, &[idx_id]);
                            let val = self.b.load_workgroup(u32_ty, p);
                            self.write_sgpr(dst_sgpr, val);
                        }
                        self.b.branch(rd_merge);
                        self.b.label(rd_merge);
                        self.invalidate_cache();
                    }
                }
            }
        }
        if !ended {
            self.emit_epilogue_return();
        }
        Ok(())
    }

    pub(crate) fn plan_masked_w64_compute(&self) -> Option<MaskedComputePlan> {
        if !self.w64.plan.coop_barrier
            || self.opts.target.wave64 != Wave64::Paired
            || self.opts.stage != ShaderStage::Compute
            || self.opts.dispatch_threads
            || self.harness.is_some()
        {
            return None;
        }
        let needs_pair_sync = self.w64.plan.active
            && self.w64.plan.max_waves > 1
            && (self.w64.plan.needs_ballot
                || self.w64.plan.needs_scalar
                || self.w64.plan.needs_xfer
                || self.w64.plan.needs_lds_sync);
        let sync_bytes = if needs_pair_sync {
            self.w64.plan.max_waves * 4
        } else {
            0
        };
        let lds_cap = 32 * 1024;
        if self.opts.lds_bytes + self.w64.plan.reserved_lds_bytes + sync_bytes > lds_cap {
            return None;
        }
        let root_region = self.cfg.structure().ok()?;
        let mut work: Vec<Region> = match root_region {
            Region::Seq(v) => v,
            other => vec![other],
        };
        let split_block_barriers = |b: usize, out: &mut Vec<MaskedItem>| -> usize {
            let insts = &self.cfg.blocks[b].insts;
            let mut seg_start = 0usize;
            for (k, inst) in insts.iter().enumerate() {
                if inst.name() == Some("s_barrier") && !self.barriers_left_out.contains(&inst.offset)
                {
                    if k > seg_start {
                        out.push(MaskedItem::InstSlice {
                            block: b,
                            start: seg_start,
                            end: k,
                            first_in_block: seg_start == 0,
                        });
                    }
                    out.push(MaskedItem::Barrier {
                        block: b,
                        inst_idx: k,
                    });
                    seg_start = k + 1;
                }
            }
            seg_start
        };
        let mut flat: Vec<MaskedItem> = Vec::new();
        let mut i = 0usize;
        while i < work.len() {
            let r = work[i].clone();
            i += 1;
            if let Region::Seq(sub) = r {
                work.splice(i..i, sub);
                continue;
            }
            if let Region::Block(b) = r {
                let tail_start = split_block_barriers(b, &mut flat);
                if tail_start > 0 {
                    let len = self.cfg.blocks[b].insts.len();
                    if tail_start < len {
                        flat.push(MaskedItem::InstSlice {
                            block: b,
                            start: tail_start,
                            end: len,
                            first_in_block: false,
                        });
                    }
                    continue;
                }
            }
            if let Region::If {
                header,
                cond_op,
                then_body,
                else_body,
            } = &r
            {
                let inst_start = split_block_barriers(*header, &mut flat);
                let rest_trivial_exit = work[i..]
                    .iter()
                    .all(|x| region_is_empty(x) || self.region_is_trivial_exit(x));
                let arm_is_exit = |arm: &Region| {
                    self.region_is_trivial_exit(arm)
                        || (rest_trivial_exit && region_is_empty(arm))
                };
                let then_exit = arm_is_exit(then_body);
                let else_exit = match else_body.as_deref() {
                    Some(e) => arm_is_exit(e),
                    None => rest_trivial_exit,
                };
                let other_has_bar = |arm: Option<&Region>| {
                    arm.is_some_and(|a| region_has_active_barrier(self.cfg, a, &self.barriers_left_out))
                };
                let tail_has_bar = work[i..]
                    .iter()
                    .any(|x| region_has_active_barrier(self.cfg, x, &self.barriers_left_out));
                if then_exit && !else_exit && (other_has_bar(else_body.as_deref()) || tail_has_bar)
                {
                    flat.push(MaskedItem::ExitBranch {
                        header: *header,
                        inst_start,
                        cond_op,
                        exit_on_true: true,
                    });
                    if let Some(eb) = else_body.as_deref() {
                        work.insert(i, eb.clone());
                    }
                    continue;
                }
                if else_exit && !then_exit && (other_has_bar(Some(then_body)) || tail_has_bar) {
                    flat.push(MaskedItem::ExitBranch {
                        header: *header,
                        inst_start,
                        cond_op,
                        exit_on_true: false,
                    });
                    work.insert(i, (**then_body).clone());
                    continue;
                }
                if inst_start > 0 {
                    flat.push(MaskedItem::IfSuffix {
                        header: *header,
                        inst_start,
                        cond_op,
                        then_body: (**then_body).clone(),
                        else_body: else_body.as_deref().cloned(),
                    });
                    continue;
                }
            }
            flat.push(MaskedItem::Region(r));
        }

        let last_barrier = flat
            .iter()
            .rposition(|it| matches!(it, MaskedItem::Barrier { .. }))?;
        let mut pre_steps = Vec::new();
        let mut saw_exit = false;
        for it in &flat[..=last_barrier] {
            match it {
                MaskedItem::Barrier { block, inst_idx } => pre_steps.push(MaskedStep::Barrier {
                    block: *block,
                    inst_idx: *inst_idx,
                }),
                MaskedItem::InstSlice {
                    block,
                    start,
                    end,
                    first_in_block,
                } => pre_steps.push(MaskedStep::InstSlice {
                    block: *block,
                    start: *start,
                    end: *end,
                    first_in_block: *first_in_block,
                }),
                MaskedItem::ExitBranch {
                    header,
                    inst_start,
                    cond_op,
                    exit_on_true,
                } => {
                    saw_exit = true;
                    pre_steps.push(MaskedStep::ExitBranch {
                        header: *header,
                        inst_start: *inst_start,
                        cond_op,
                        exit_on_true: *exit_on_true,
                    });
                }
                MaskedItem::IfSuffix {
                    header,
                    inst_start,
                    cond_op,
                    then_body,
                    else_body,
                } => {
                    if region_has_active_barrier(self.cfg, then_body, &self.barriers_left_out)
                        || !region_has_no_exits(then_body, 0)
                        || else_body.as_ref().is_some_and(|e| {
                            region_has_active_barrier(self.cfg, e, &self.barriers_left_out)
                                || !region_has_no_exits(e, 0)
                        })
                    {
                        return None;
                    }
                    pre_steps.push(MaskedStep::IfSuffix {
                        header: *header,
                        inst_start: *inst_start,
                        cond_op,
                        then_body: then_body.clone(),
                        else_body: else_body.clone(),
                    });
                }
                MaskedItem::Region(r) => {
                    if region_has_active_barrier(self.cfg, r, &self.barriers_left_out)
                        || !region_has_no_exits(r, 0)
                    {
                        return None;
                    }
                    pre_steps.push(MaskedStep::Body(r.clone()));
                }
            }
        }
        let mut post_tail = Vec::new();
        for it in &flat[last_barrier + 1..] {
            match it {
                MaskedItem::Barrier { .. } => return None,
                MaskedItem::InstSlice {
                    block,
                    start,
                    end,
                    first_in_block,
                } => post_tail.push(MaskedPostStep::InstSlice {
                    block: *block,
                    start: *start,
                    end: *end,
                    first_in_block: *first_in_block,
                }),
                MaskedItem::ExitBranch {
                    header,
                    inst_start,
                    cond_op,
                    exit_on_true,
                } => {
                    let (tb, eb) = if *exit_on_true {
                        (Region::Return, None)
                    } else {
                        (Region::Seq(Vec::new()), Some(Region::Return))
                    };
                    post_tail.push(MaskedPostStep::IfSuffix {
                        header: *header,
                        inst_start: *inst_start,
                        cond_op,
                        then_body: tb,
                        else_body: eb,
                    });
                }
                MaskedItem::IfSuffix {
                    header,
                    inst_start,
                    cond_op,
                    then_body,
                    else_body,
                } => {
                    if region_has_active_barrier(self.cfg, then_body, &self.barriers_left_out)
                        || else_body.as_ref().is_some_and(|e| {
                            region_has_active_barrier(self.cfg, e, &self.barriers_left_out)
                        })
                    {
                        return None;
                    }
                    post_tail.push(MaskedPostStep::IfSuffix {
                        header: *header,
                        inst_start: *inst_start,
                        cond_op,
                        then_body: then_body.clone(),
                        else_body: else_body.clone(),
                    });
                }
                MaskedItem::Region(r) => {
                    if region_has_active_barrier(self.cfg, r, &self.barriers_left_out) {
                        return None;
                    }
                    post_tail.push(MaskedPostStep::Region(r.clone()));
                }
            }
        }
        Some(MaskedComputePlan {
            pre_steps,
            post_tail,
            has_exit: saw_exit,
        })
    }

    fn lower_block_inst_slice(
        &mut self,
        block: usize,
        start: usize,
        end: usize,
        first_in_block: bool,
    ) -> Result<(), SpirvError> {
        let blk = &self.cfg.blocks[block];
        self.last_block = Some(blk.id);
        if start >= end {
            return Ok(());
        }
        if first_in_block && start == 0 {
            let sub = super::cfg::BasicBlock {
                id: blk.id,
                offset: blk.offset,
                insts: blk.insts[..end].to_vec(),
                term: blk.term.clone(),
            };
            self.lower_block_body(&sub)
        } else {
            for si in &blk.insts[start..end] {
                self.exec_all = false;
                self.lower_inst(si)?;
            }
            Ok(())
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_masked_if_suffix(
        &mut self,
        header: usize,
        inst_start: usize,
        cond_op: &'static str,
        then_body: &Region,
        else_body: Option<&Region>,
        local_meta: Option<&CoopLocalMeta>,
        block_yields: &[bool],
        cont_live: Option<(&[bool; 128], bool, &[bool])>,
        after_has_code: bool,
    ) -> Result<bool, SpirvError> {
        let h_len = self.cfg.blocks[header].insts.len();
        self.lower_block_inst_slice(header, inst_start, h_len, inst_start == 0)?;
        let cond = self.eval_branch_cond_in_block(cond_op, Some(header));
        let merge_lbl = self.b.alloc_id();
        let then_lbl = self.b.alloc_id();
        let lower_arm = |ctx: &mut Self, arm: &Region| -> Result<bool, SpirvError> {
            if let Some(lm) = local_meta {
                ctx.lower_region_local_half_rec(arm, lm, block_yields, cont_live, after_has_code)
            } else {
                ctx.lower_region(arm)
            }
        };
        let (then_ended, else_ended) = if let Some(else_r) = else_body {
            let else_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(cond, then_lbl, else_lbl);
            self.b.label(then_lbl);
            self.invalidate_cache();
            let te = lower_arm(self, then_body)?;
            if !te {
                self.b.branch(merge_lbl);
            }
            self.b.label(else_lbl);
            self.invalidate_cache();
            let ee = lower_arm(self, else_r)?;
            if !ee {
                self.b.branch(merge_lbl);
            }
            (te, ee)
        } else {
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(cond, then_lbl, merge_lbl);
            self.b.label(then_lbl);
            self.invalidate_cache();
            let te = lower_arm(self, then_body)?;
            if !te {
                self.b.branch(merge_lbl);
            }
            (te, false)
        };
        if then_ended && else_ended {
            self.b.label(merge_lbl);
            self.b.emit(OP_UNREACHABLE, &[]);
            return Ok(true);
        }
        self.b.label(merge_lbl);
        self.invalidate_cache();
        Ok(false)
    }

    pub(crate) fn lower_masked_w64_compute(
        &mut self,
        plan: &MaskedComputePlan,
    ) -> Result<(), SpirvError> {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sem_ar = self
            .b
            .const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);

        let needs_pair_sync = self.w64.plan.active
            && self.w64.plan.max_waves > 1
            && !self.w64.plan.needs_sync
            && (self.w64.plan.needs_ballot
                || self.w64.plan.needs_scalar
                || self.w64.plan.needs_xfer
                || self.w64.plan.needs_lds_sync);
        if needs_pair_sync {
            self.w64.plan.needs_sync = true;
            let sync_var = self.w64_sync_var();
            let lid = self.load_local_invocation_index();
            let max_waves = self.b.const_u32(self.w64.plan.max_waves);
            let zero = self.b.const_u32(0);
            let do_init = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[lid, max_waves]);
            let then_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(do_init, then_lbl, merge_lbl);
            self.b.label(then_lbl);
            let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);
            let p = self.b.access_chain(ptr_ty, sync_var, &[lid]);
            self.b.store_workgroup(p, zero);
            self.b.branch(merge_lbl);
            self.b.label(merge_lbl);
            self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem_ar]);
            self.invalidate_cache();
        }

        let block_yields = compute_block_yields(
            self.cfg,
            &self.w64.plan,
            &self.lane_regs,
            &self.w64.uniform_readfirstlanes,
            &self.w64.local_ballots,
            &self.barriers_left_out,
        );
        let local_meta = self
            .w64
            .active()
            .then(|| CoopLocalMeta::new(self.cfg, self.w64.plan, &self.lane_regs));
        let no_live = [false; 128];

        let cf = self.b.const_bool(false);
        let exited_var = self.b.local_var_init(bool_ty, cf);
        let mut guard_active = false;

        // Keep `coop_barrier = true` through `pre_steps` so `loop_turn_impl` breaks out of guarded
        // loops rather than emitting `OpReturn` before trailing top-level workgroup barriers.
        let prev_coop = self.w64.plan.coop_barrier;
        let res: Result<(), SpirvError> = (|| {
            let post_entry_blk = |pidx: usize| -> Option<usize> {
                for p in &plan.post_tail[pidx..] {
                    match p {
                        MaskedPostStep::InstSlice {
                            block,
                            first_in_block: true,
                            start: 0,
                            ..
                        } => return Some(*block),
                        MaskedPostStep::IfSuffix {
                            header,
                            inst_start: 0,
                            ..
                        } => return Some(*header),
                        MaskedPostStep::Region(r) => {
                            if let Some(b) = region_entry_block(r) {
                                return Some(b);
                            }
                        }
                        MaskedPostStep::InstSlice { .. } | MaskedPostStep::IfSuffix { .. } => {
                            return None;
                        }
                    }
                }
                None
            };
            let step_entry_blk = |idx: usize| -> Option<usize> {
                for s in &plan.pre_steps[idx..] {
                    match s {
                        MaskedStep::Barrier { block, inst_idx: 0 } => return Some(*block),
                        MaskedStep::Barrier { .. } => return None,
                        MaskedStep::InstSlice {
                            block,
                            first_in_block: true,
                            start: 0,
                            ..
                        } => return Some(*block),
                        MaskedStep::ExitBranch {
                            header,
                            inst_start: 0,
                            ..
                        }
                        | MaskedStep::IfSuffix {
                            header,
                            inst_start: 0,
                            ..
                        } => return Some(*header),
                        MaskedStep::Body(r) => {
                            if let Some(b) = region_entry_block(r) {
                                return Some(b);
                            }
                        }
                        MaskedStep::InstSlice { .. }
                        | MaskedStep::ExitBranch { .. }
                        | MaskedStep::IfSuffix { .. } => return None,
                    }
                }
                post_entry_blk(0)
            };
            let run_guarded = |ctx: &mut Self,
                               guard: bool,
                               f: &mut dyn FnMut(&mut Self) -> Result<(), SpirvError>|
             -> Result<(), SpirvError> {
                if guard {
                    let ex = ctx.b.load(bool_ty, exited_var);
                    let alive = ctx.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[ex]);
                    let body_lbl = ctx.b.alloc_id();
                    let merge_lbl = ctx.b.alloc_id();
                    ctx.b.selection_merge(merge_lbl);
                    ctx.b.branch_cond(alive, body_lbl, merge_lbl);
                    ctx.b.label(body_lbl);
                    ctx.invalidate_cache();
                    f(ctx)?;
                    ctx.b.branch(merge_lbl);
                    ctx.b.label(merge_lbl);
                    ctx.invalidate_cache();
                    Ok(())
                } else {
                    f(ctx)
                }
            };
            for (step_idx, step) in plan.pre_steps.iter().enumerate() {
                match step {
                    MaskedStep::Barrier { .. } => {
                        self.w64_lds_written = false;
                        self.w64_lds_read = false;
                        self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem_ar]);
                        self.invalidate_cache();
                    }
                    MaskedStep::InstSlice {
                        block,
                        start,
                        end,
                        first_in_block,
                    } => {
                        run_guarded(self, guard_active, &mut |ctx| {
                            ctx.lower_block_inst_slice(*block, *start, *end, *first_in_block)
                        })?;
                    }
                    MaskedStep::ExitBranch {
                        header,
                        inst_start,
                        cond_op,
                        exit_on_true,
                    } => {
                        run_guarded(self, guard_active, &mut |ctx| {
                            let h_len = ctx.cfg.blocks[*header].insts.len();
                            ctx.lower_block_inst_slice(*header, *inst_start, h_len, *inst_start == 0)?;
                            let cond = ctx.eval_branch_cond_in_block(cond_op, Some(*header));
                            let did_exit = if *exit_on_true {
                                cond
                            } else {
                                ctx.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[cond])
                            };
                            let cur = ctx.b.load(bool_ty, exited_var);
                            let next = ctx.b.emit_res(OP_LOGICAL_OR, bool_ty, &[cur, did_exit]);
                            ctx.b.store(exited_var, next);
                            Ok(())
                        })?;
                        guard_active = true;
                    }
                    MaskedStep::IfSuffix {
                        header,
                        inst_start,
                        cond_op,
                        then_body,
                        else_body,
                    } => {
                        let next_blk = step_entry_blk(step_idx + 1);
                        let cl = local_meta.as_ref().and_then(|lm| {
                            next_blk.map(|b| {
                                (
                                    &lm.live_in[b],
                                    lm.scc_live_in[b],
                                    lm.lane_live_in[b].as_slice(),
                                )
                            })
                        });
                        run_guarded(self, guard_active, &mut |ctx| {
                            let _ = ctx.lower_masked_if_suffix(
                                *header,
                                *inst_start,
                                cond_op,
                                then_body,
                                else_body.as_ref(),
                                local_meta.as_ref(),
                                &block_yields,
                                cl,
                                true,
                            )?;
                            Ok(())
                        })?;
                    }
                    MaskedStep::Body(r) => {
                        let next_blk = step_entry_blk(step_idx + 1);
                        let cl = local_meta.as_ref().and_then(|lm| {
                            next_blk.map(|b| {
                                (
                                    &lm.live_in[b],
                                    lm.scc_live_in[b],
                                    lm.lane_live_in[b].as_slice(),
                                )
                            })
                        });
                        run_guarded(self, guard_active, &mut |ctx| {
                            if let Some(ref lm) = local_meta {
                                let _ = ctx.lower_region_local_half_rec(
                                    r,
                                    lm,
                                    &block_yields,
                                    cl,
                                    true,
                                )?;
                            } else {
                                let _ = ctx.lower_region(r)?;
                            }
                            Ok(())
                        })?;
                    }
                }
            }
            if plan.has_exit {
                let ex = self.b.load(bool_ty, exited_var);
                let ret_lbl = self.b.alloc_id();
                let cont_lbl = self.b.alloc_id();
                self.b.selection_merge(cont_lbl);
                self.b.branch_cond(ex, ret_lbl, cont_lbl);
                self.b.label(ret_lbl);
                self.emit_epilogue_return();
                self.b.label(cont_lbl);
                self.invalidate_cache();
            }
            self.w64.plan.coop_barrier = false;
            let mut ended = false;
            for (pidx, pstep) in plan.post_tail.iter().enumerate() {
                let after_has_code = plan.post_tail[pidx + 1..].iter().any(|x| match x {
                    MaskedPostStep::Region(r) => {
                        !region_is_empty(r) && !self.region_is_trivial_exit(r)
                    }
                    MaskedPostStep::InstSlice { start, end, .. } => start < end,
                    MaskedPostStep::IfSuffix { .. } => true,
                });
                let cl = local_meta.as_ref().map(|lm| {
                    if let Some(nb) = post_entry_blk(pidx + 1) {
                        (
                            &lm.live_in[nb],
                            lm.scc_live_in[nb],
                            lm.lane_live_in[nb].as_slice(),
                        )
                    } else {
                        (&no_live, false, lm.no_lanes_live.as_slice())
                    }
                });
                match pstep {
                    MaskedPostStep::InstSlice {
                        block,
                        start,
                        end,
                        first_in_block,
                    } => {
                        self.lower_block_inst_slice(*block, *start, *end, *first_in_block)?;
                    }
                    MaskedPostStep::IfSuffix {
                        header,
                        inst_start,
                        cond_op,
                        then_body,
                        else_body,
                    } => {
                        if self.lower_masked_if_suffix(
                            *header,
                            *inst_start,
                            cond_op,
                            then_body,
                            else_body.as_ref(),
                            local_meta.as_ref(),
                            &block_yields,
                            cl,
                            after_has_code,
                        )? {
                            ended = true;
                            break;
                        }
                    }
                    MaskedPostStep::Region(r) => {
                        let e = if let Some(ref lm) = local_meta {
                            self.lower_region_local_half_rec(
                                r,
                                lm,
                                &block_yields,
                                cl,
                                after_has_code,
                            )?
                        } else {
                            self.lower_region(r)?
                        };
                        if e {
                            ended = true;
                            break;
                        }
                    }
                }
            }
            if !ended {
                self.emit_epilogue_return();
            }
            Ok(())
        })();
        self.w64.plan.coop_barrier = prev_coop;
        res
    }

    pub(crate) fn lower_structured_paired_w64(
        &mut self,
        region: &Region,
    ) -> Result<bool, SpirvError> {
        let block_yields = compute_block_yields(
            self.cfg,
            &self.w64.plan,
            &self.lane_regs,
            &self.w64.uniform_readfirstlanes,
            &self.w64.local_ballots,
            &self.barriers_left_out,
        );
        if !region_has_yield(region, &block_yields) {
            return self.lower_region(region);
        }
        let local_meta = CoopLocalMeta::new(self.cfg, self.w64.plan, &self.lane_regs);
        let no_live = [false; 128];
        let cont_live = Some((&no_live, false, local_meta.no_lanes_live.as_slice()));
        self.lower_region_local_half_rec(region, &local_meta, &block_yields, cont_live, false)
    }

    fn region_is_trivial_exit(&self, r: &Region) -> bool {
        match r {
            Region::Return => true,
            Region::End(b) => self.cfg.blocks[*b].insts.is_empty(),
            Region::Seq(v) => !v.is_empty() && v.iter().all(|x| self.region_is_trivial_exit(x)),
            _ => false,
        }
    }

    fn lower_with_local_half_meta(
        &mut self,
        items: &[Region],
        meta: &LocalHalfMeta,
    ) -> Result<bool, SpirvError> {
        let prev_half = self.w64_local_half;
        let prev_scc = std::mem::replace(&mut self.w64_local_scc64, meta.scc64.clone());
        let prev_gwf = std::mem::replace(
            &mut self.w64_guarded_waterfalls,
            meta.guarded_waterfalls.clone(),
        );
        let prev_vcc = std::mem::replace(
            &mut self.w64_local_vcc_branches,
            meta.local_vcc_branches.clone(),
        );
        self.w64_local_half = true;
        let mut ended = false;
        let mut res = Ok(());
        for item in items {
            match self.lower_region(item) {
                Ok(e) => {
                    if e {
                        ended = true;
                        break;
                    }
                }
                Err(err) => {
                    res = Err(err);
                    break;
                }
            }
        }
        self.w64_local_half = prev_half;
        self.w64_local_scc64 = prev_scc;
        self.w64_guarded_waterfalls = prev_gwf;
        self.w64_local_vcc_branches = prev_vcc;
        res?;
        Ok(ended)
    }

    fn lower_region_local_half_rec(
        &mut self,
        region: &Region,
        local_meta: &CoopLocalMeta,
        block_yields: &[bool],
        cont_live: Option<(&[bool; 128], bool, &[bool])>,
        after_has_code: bool,
    ) -> Result<bool, SpirvError> {
        if !region_has_yield(region, block_yields) {
            return self.lower_region(region);
        }
        match region {
            Region::Seq(items) => {
                let mut i = 0usize;
                while i < items.len() {
                    if items[i..].iter().any(|r| region_has_yield(r, block_yields)) {
                        let env = local_meta.env(
                            self.cfg,
                            &self.lane_regs,
                            &self.w64.uniform_readfirstlanes,
                            &self.exec_in,
                        );
                        let tail_has_barrier = items[i..].iter().any(|r| {
                            region_has_active_barrier(self.cfg, r, &self.barriers_left_out)
                        });
                        if !after_has_code
                            && !tail_has_barrier
                            && let Some(half_meta) =
                                env.check_local_half_suffix_with_exits(&items[i..], block_yields)
                        {
                            return self.lower_with_local_half_meta(&items[i..], &half_meta);
                        }
                        if let Some((len, half_meta)) =
                            env.find_local_half_prefix(&items[i..], block_yields, cont_live)
                        {
                            if self.lower_with_local_half_meta(&items[i..i + len], &half_meta)? {
                                return Ok(true);
                            }
                            i += len;
                            continue;
                        }
                    }
                    let rest_has_code = after_has_code
                        || items[i + 1..]
                            .iter()
                            .any(|r| !region_is_empty(r) && !self.region_is_trivial_exit(r));
                    let no_live = [false; 128];
                    let next_live = items[i + 1..]
                        .iter()
                        .find(|r| !region_is_empty(r))
                        .map_or(cont_live, |next_r| match next_r {
                            Region::Return => {
                                Some((&no_live, false, local_meta.no_lanes_live.as_slice()))
                            }
                            _ => region_entry_block(next_r).map(|b| {
                                (
                                    &local_meta.live_in[b],
                                    local_meta.scc_live_in[b],
                                    local_meta.lane_live_in[b].as_slice(),
                                )
                            }),
                        });
                    if self.lower_region_local_half_rec(
                        &items[i],
                        local_meta,
                        block_yields,
                        next_live,
                        rest_has_code,
                    )? {
                        return Ok(true);
                    }
                    i += 1;
                }
                Ok(false)
            }
            Region::If {
                header,
                cond_op,
                then_body,
                else_body,
            } => {
                let env = local_meta.env(
                    self.cfg,
                    &self.lane_regs,
                    &self.w64.uniform_readfirstlanes,
                    &self.exec_in,
                );
                if !after_has_code
                    && !region_has_active_barrier(self.cfg, region, &self.barriers_left_out)
                    && let Some(half_meta) = env.check_local_half_suffix_with_exits(
                        std::slice::from_ref(region),
                        block_yields,
                    )
                {
                    return self
                        .lower_with_local_half_meta(std::slice::from_ref(region), &half_meta);
                }
                if let Some((_, half_meta)) = env.find_local_half_prefix(
                    std::slice::from_ref(region),
                    block_yields,
                    cont_live,
                ) {
                    return self
                        .lower_with_local_half_meta(std::slice::from_ref(region), &half_meta);
                }
                self.lower_block_body(&self.cfg.blocks[*header])?;
                let then_empty = self.region_is_empty(then_body);
                let else_empty = else_body
                    .as_deref()
                    .is_none_or(|er| self.region_is_empty(er));
                if then_empty && else_empty {
                    return Ok(false);
                }
                let _tally = super::op_tally::structure(cond_op, "if");
                let cond = self.eval_branch_cond_in_block(cond_op, Some(*header));
                self.lower_if_arms(
                    cond,
                    then_empty,
                    else_empty,
                    |ctx| {
                        ctx.lower_region_local_half_rec(
                            then_body,
                            local_meta,
                            block_yields,
                            cont_live,
                            after_has_code,
                        )
                    },
                    |ctx| {
                        ctx.lower_region_local_half_rec(
                            else_body.as_deref().expect("checked non-empty"),
                            local_meta,
                            block_yields,
                            cont_live,
                            after_has_code,
                        )
                    },
                )
            }
            Region::Loop(body) => {
                let env = local_meta.env(
                    self.cfg,
                    &self.lane_regs,
                    &self.w64.uniform_readfirstlanes,
                    &self.exec_in,
                );
                if !after_has_code
                    && !region_has_active_barrier(self.cfg, region, &self.barriers_left_out)
                    && let Some(half_meta) = env.check_local_half_suffix_with_exits(
                        std::slice::from_ref(region),
                        block_yields,
                    )
                {
                    return self
                        .lower_with_local_half_meta(std::slice::from_ref(region), &half_meta);
                }
                if let Some((_, half_meta)) = env.find_local_half_prefix(
                    std::slice::from_ref(region),
                    block_yields,
                    cont_live,
                ) {
                    return self
                        .lower_with_local_half_meta(std::slice::from_ref(region), &half_meta);
                }
                let body_cont_live = region_entry_block(body).map(|b| {
                    (
                        &local_meta.live_in[b],
                        local_meta.scc_live_in[b],
                        local_meta.lane_live_in[b].as_slice(),
                    )
                });
                self.lower_loop_with(body, |ctx| {
                    ctx.lower_region_local_half_rec(
                        body,
                        local_meta,
                        block_yields,
                        body_cont_live,
                        true,
                    )
                })
            }
            _ => self.lower_region(region),
        }
    }
}
