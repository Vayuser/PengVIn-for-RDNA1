
use super::*;

#[derive(Debug, Clone, Copy)]
pub(super) enum RawTMin {
    Zero,
    Value(Value),
}

#[derive(Debug, Clone)]
pub(super) enum RawCallbackKind {
    Inline {
        block: usize,
        start: usize,
        end: usize,
    },
    Blocks {
        blocks: Vec<usize>,
        merge_block: usize,
    },
}

#[derive(Debug, Clone, Copy)]
pub(super) enum RawCommitDecision {
    Always,
    Never,
    Mask {
        mask_val: Value,
        site: Site,
        invert: bool,
    },
}

#[derive(Debug, Clone)]
pub(super) struct RawCallback {
    pub kind: RawCallbackKind,
    pub cand_t: Value,
    pub cand_inv_d: Option<Value>,
    pub cand_u: Option<Value>,
    pub cand_v: Option<Value>,
    pub cand_ff: Option<Value>,
    pub cand_tris: Vec<Value>,
    pub cand_insts: Vec<Value>,
    pub cand_flags: Vec<Value>,
    pub cand_flag_init: u32,
    pub committed_t_old: Value,
    pub committed_tri_old: Option<Value>,
    pub committed_inst_old: Option<Value>,
    pub committed_u_old: Option<Value>,
    pub committed_v_old: Option<Value>,
    pub committed_ff_old: Option<Value>,
    pub commit_decision: RawCommitDecision,
    pub abort_on_commit: bool,
    pub prebound_lanes: Vec<(Value, PreboundLane)>,
    pub forwarded_in_loop_vals: Vec<(Value, Value)>,
}

#[derive(Debug, Clone)]
pub(super) struct RawAccumulator {
    pub header_phi: Value,
    pub in_loop_vals: Vec<Value>,
    pub next_val: Value,
    pub out_vals: Vec<Value>,
}

pub(super) struct TriHitInfo {
    pub tmin: RawTMin,
    pub accept_first_hit: bool,
    pub cull_non_opaque: bool,
    pub cull_opaque: bool,
    pub hit_tri_phi: Option<Value>,
    pub hit_inst_phi: Option<Value>,
    pub hit_u_phi: Option<Value>,
    pub hit_v_phi: Option<Value>,
    pub hit_ff_phi: Option<Value>,
    pub callback: Option<RawCallback>,
    pub flags_phi: Option<Value>,
    pub hit_and_cb_blocks: HashSet<usize>,
    pub bvh_tri_setup_sites: HashSet<Site>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn find_triangle_hit_info(
    ir: &SsaProg,
    ex: &ExecInfo,
    header: usize,
    _latch: usize,
    loop_blocks: &HashSet<usize>,
    bvh_res: [Value; 4],
    tmax_phi: Option<Value>,
    leaf: &LeafFetchInfo,
    inst_info: &InstanceBlockInfo,
) -> Result<TriHitInfo, String> {
    let num_vals = expand_forward_in_loop(ir, bvh_res[0], header, loop_blocks);
    let denom_vals = expand_forward_in_loop(ir, bvh_res[1], header, loop_blocks);
    let u_num_vals = expand_forward_in_loop(ir, bvh_res[2], header, loop_blocks);
    let v_num_vals = expand_forward_in_loop(ir, bvh_res[3], header, loop_blocks);
    let rcp_site = denom_vals
        .iter()
        .find_map(|dv| {
            ir.inst_uses.get(dv).and_then(|uses| {
                uses.iter()
                    .copied()
                    .find(|&s| loop_blocks.contains(&s.0) && ir.inst(s).name() == "v_rcp_f32")
            })
        })
        .ok_or("cannot find v_rcp_f32 of bvh denom in triangle block")?;
    let tri_block = rcp_site.0;
    let inv_d = primary_write(ir.inst(rcp_site)).ok_or("missing rcp dst")?;

    let mut v_t = None;
    let mut flags_vals_roots: Vec<Value> = Vec::new();
    let mut flags_phi = None;
    for inst in &ir.blocks[tri_block].insts {
        let name = inst.name();
        if matches!(name, "v_mul_legacy_f32" | "v_mul_f32")
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
        {
            let a = read_op(inst, &v.src[0]);
            let b = read_op(inst, &v.src[1]);
            if (a == Some(inv_d) && b.is_some_and(|x| num_vals.contains(&x)))
                || (b == Some(inv_d) && a.is_some_and(|x| num_vals.contains(&x)))
            {
                v_t = primary_write(inst);
            }
        }
        if name == "v_bfe_i32"
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 3
            && const_u32(&v.src[1]) == Some(2)
            && const_u32(&v.src[2]) == Some(2)
            && let Some(fv) = read_op(inst, &v.src[0])
        {
            flags_vals_roots.push(fv);
            flags_phi = ir.trace_to_header_phi(fv, header, loop_blocks);
            if let Some(fp) = flags_phi {
                flags_vals_roots.push(fp);
            }
        }
    }
    let v_t = v_t.ok_or("cannot find t = inv_d * num in triangle block")?;
    flags_vals_roots.push(inst_info.flags_bfi_val);

    let is_tmax_val = |tv: Value| {
        tmax_phi.is_some() && ir.trace_to_header_phi(tv, header, loop_blocks) == tmax_phi
    };
    let mut tmin = None;
    let mut tmax_in_tri = None;
    for inst in &ir.blocks[tri_block].insts {
        let name = inst.name();
        if !name.starts_with("v_cmp_") || !name.ends_with("_f32") {
            continue;
        }
        let Fields::Valu(v) = &inst.fields else {
            continue;
        };
        if v.src.len() < 2 {
            continue;
        }
        let s0 = read_op(inst, &v.src[0]);
        let s1 = read_op(inst, &v.src[1]);
        match name {
            "v_cmp_gt_f32" if s1 == Some(v_t) => {
                if const_u32(&v.src[0]) == Some(0) {
                    tmin = Some(RawTMin::Zero);
                } else if let Some(tv) = s0
                    && is_tmax_val(tv)
                {
                    tmax_in_tri = Some(tv);
                }
            }
            "v_cmp_le_f32" if const_u32(&v.src[0]) == Some(0) && s1 == Some(v_t) => {
                tmin = Some(RawTMin::Zero);
            }
            "v_cmp_lt_f32" if s0 == Some(v_t) => {
                if let Some(tv) = s1 {
                    if is_tmax_val(tv) {
                        tmax_in_tri = Some(tv);
                    } else if !ir
                        .def_block
                        .get(&tv)
                        .is_some_and(|b| loop_blocks.contains(b))
                    {
                        tmin = Some(RawTMin::Value(tv));
                    }
                } else if const_u32(&v.src[1]) == Some(0) {
                    tmin = Some(RawTMin::Zero);
                }
            }
            "v_cmp_ge_f32" if s0 == Some(v_t) => {
                if let Some(tv) = s1 {
                    if is_tmax_val(tv) {
                        tmax_in_tri = Some(tv);
                    } else if !ir
                        .def_block
                        .get(&tv)
                        .is_some_and(|b| loop_blocks.contains(b))
                    {
                        tmin = Some(RawTMin::Value(tv));
                    }
                }
            }
            _ => {}
        }
    }
    let tmin = tmin.ok_or("cannot determine TMin in triangle block")?;

    let tri_accept_block = match ir.blocks[tri_block].term {
        Terminator::Branch {
            taken, not_taken, ..
        } => {
            let is_accept = |b: usize| {
                loop_blocks.contains(&b)
                    && ir.blocks[b].insts.iter().any(|inst| {
                        matches!(inst.name(), "v_cmpx_ne_u32" | "v_cmpx_ne_i32")
                            || (inst.name() == "v_cmp_lt_f32"
                                && matches!(&inst.fields, Fields::Valu(v)
                                    if v.src.len() >= 2 && read_op(inst, &v.src[1]) == Some(inv_d)))
                            || (matches!(inst.name(), "v_mul_f32" | "v_mul_legacy_f32")
                                && matches!(&inst.fields, Fields::Valu(v)
                                    if v.src.len() >= 2
                                        && (read_op(inst, &v.src[0]) == Some(inv_d)
                                            || read_op(inst, &v.src[1]) == Some(inv_d))))
                            || (inst.name() == "v_mov_b32"
                                && matches!(&inst.fields, Fields::Valu(v)
                                    if v.src.len() == 1 && read_op(inst, &v.src[0]) == Some(v_t)))
                    })
            };
            if is_accept(not_taken) {
                Some(not_taken)
            } else if is_accept(taken) {
                Some(taken)
            } else {
                None
            }
        }
        _ => None,
    };

    let search_blk = tri_accept_block.unwrap_or(tri_block);
    let mut predicated_nonop = false;
    let nonop_idx = ir.blocks[search_blk]
        .insts
        .iter()
        .position(|inst| {
            matches!(inst.name(), "v_cmpx_ne_u32" | "v_cmpx_ne_i32")
                && matches!(&inst.fields, Fields::Valu(v)
                    if v.src.len() >= 2 && const_u32(&v.src[0]) == Some(1))
        })
        .or_else(|| {
            tri_accept_block?;
            let restores_exec = |b: usize| {
                ir.blocks[b].insts.iter().any(|inst| {
                    matches!(inst.name(), "s_mov_b32" | "s_mov_b64")
                        && inst.writes.iter().any(|&(r, _)| r == Reg::S(EXEC))
                })
            };
            let has_exec_restore = restores_exec(search_blk)
                || matches!(ir.blocks[search_blk].term, Terminator::Jump(m) if loop_blocks.contains(&m) && restores_exec(m));
            if !has_exec_restore {
                return None;
            }
            let idx = ir.blocks[search_blk].insts.iter().position(|inst| {
                matches!(inst.name(), "v_cmp_ne_u32" | "v_cmp_ne_i32")
                    && matches!(&inst.fields, Fields::Valu(v)
                        if v.src.len() >= 2
                            && const_u32(&v.src[0]) == Some(1)
                            && read_op(inst, &v.src[1])
                                .and_then(|ov| ir.def_inst.get(&ov).copied())
                                .is_some_and(|os| {
                                    let oi = ir.inst(os);
                                    oi.name() == "v_and_or_b32"
                                        && matches!(&oi.fields, Fields::Valu(ovf)
                                            if ovf.src.len() >= 3
                                                && ((const_u32(&ovf.src[0]) == Some(1)
                                                    && read_op(oi, &ovf.src[1])
                                                        .is_some_and(|x| leaf.tri_dw12_vals.contains(&x)))
                                                    || (const_u32(&ovf.src[1]) == Some(1)
                                                        && read_op(oi, &ovf.src[0])
                                                            .is_some_and(|x| leaf.tri_dw12_vals.contains(&x)))))
                                }))
            });
            if idx.is_some() {
                predicated_nonop = true;
            }
            idx
        });

    let scan_end = nonop_idx.unwrap_or(ir.blocks[search_blk].insts.len());
    let mut cand_u = None;
    let mut cand_v = None;
    let mut cand_ff = None;
    let mut opaque_sets_state_zero = false;
    for inst in &ir.blocks[search_blk].insts[..scan_end] {
        let name = inst.name();
        if matches!(name, "v_mul_legacy_f32" | "v_mul_f32")
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
        {
            let a = read_op(inst, &v.src[0]);
            let b = read_op(inst, &v.src[1]);
            if (a == Some(inv_d) && b.is_some_and(|x| u_num_vals.contains(&x)))
                || (b == Some(inv_d) && a.is_some_and(|x| u_num_vals.contains(&x)))
            {
                cand_u = primary_write(inst);
            } else if (a == Some(inv_d) && b.is_some_and(|x| v_num_vals.contains(&x)))
                || (b == Some(inv_d) && a.is_some_and(|x| v_num_vals.contains(&x)))
            {
                cand_v = primary_write(inst);
            }
        }
        if name == "v_xor_b32"
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
        {
            let is_fe_ff = |op: &Operand| {
                read_op(inst, op)
                    .and_then(|val| ir.def_inst.get(&val).copied())
                    .is_some_and(|s| {
                        let di = ir.inst(s);
                        di.name() == "v_cndmask_b32"
                            && matches!(&di.fields, Fields::Valu(dv)
                                if dv.src.len() >= 2
                                    && (const_u32(&dv.src[0]) == Some(0xff)
                                        || const_u32(&dv.src[1]) == Some(0xff)))
                    })
            };
            if is_fe_ff(&v.src[0]) || is_fe_ff(&v.src[1]) {
                cand_ff = primary_write(inst);
            }
        }
        if name == "v_cndmask_b32"
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
            && ((const_u32(&v.src[0]) == Some(0) && const_u32(&v.src[1]) == Some(3))
                || (const_u32(&v.src[0]) == Some(3) && const_u32(&v.src[1]) == Some(0)))
            && let Some(w) = primary_write(inst)
            && feeds_latch_state_check(ir, w, loop_blocks)
        {
            opaque_sets_state_zero = true;
        }
    }
    if let Some(ni) = nonop_idx
        && ni > 0
    {
        for inst in &ir.blocks[search_blk].insts[ni.saturating_sub(4)..ni] {
            if inst.name() == "v_mov_b32"
                && let Fields::Valu(v) = &inst.fields
                && v.src.len() == 1
                && const_u32(&v.src[0]) == Some(0)
                && let Some(w) = primary_write(inst)
                && feeds_latch_state_check(ir, w, loop_blocks)
            {
                opaque_sets_state_zero = true;
            }
        }
    }

    if nonop_idx.is_none() {
        let mut cull_non_opaque = false;
        let mut cull_opaque = false;
        let check_blks: Vec<usize> = std::iter::once(tri_block)
            .chain(
                ir.blocks[tri_block]
                    .preds
                    .iter()
                    .copied()
                    .filter(|pr| loop_blocks.contains(pr)),
            )
            .collect();
        for cb in check_blks {
            for inst in &ir.blocks[cb].insts {
                if inst.name() == "v_and_or_b32"
                    && let Fields::Valu(v) = &inst.fields
                    && v.src.len() >= 3
                    && const_u32(&v.src[1]) == Some(1)
                    && read_op(inst, &v.src[0]).is_some_and(|x| leaf.tri_dw12_vals.contains(&x))
                    && let Some(op_v) = primary_write(inst)
                    && let Some(uses) = ir.inst_uses.get(&op_v)
                {
                    for &u in uses {
                        if u.0 != cb {
                            continue;
                        }
                        let ui = ir.inst(u);
                        if let Fields::Valu(uv) = &ui.fields
                            && uv.src.len() >= 2
                            && (const_u32(&uv.src[0]) == Some(1)
                                || const_u32(&uv.src[1]) == Some(1))
                        {
                            if matches!(
                                ui.name(),
                                "v_cmp_eq_u32" | "v_cmpx_eq_u32" | "v_cmp_eq_i32" | "v_cmpx_eq_i32"
                            ) {
                                cull_non_opaque = true;
                            } else if matches!(
                                ui.name(),
                                "v_cmp_ne_u32" | "v_cmpx_ne_u32" | "v_cmp_ne_i32" | "v_cmpx_ne_i32"
                            ) {
                                cull_opaque = true;
                            }
                        }
                    }
                }
            }
        }

        let mut hit_tri_phi = None;
        let mut hit_inst_phi = None;
        let mut hit_u_phi = None;
        let mut hit_v_phi = None;
        let mut hit_ff_phi = None;

        for inst in &ir.blocks[search_blk].insts {
            let mut pairs: Vec<(Value, Option<Value>)> = Vec::new();
            if inst.name() == "v_lshrrev_b64"
                && let Fields::Valu(v) = &inst.fields
                && v.src.len() >= 2
                && const_u32(&v.src[0]) == Some(0)
            {
                for (dword, &(_, w)) in inst.writes.iter().enumerate() {
                    let src_v = match &v.src[1] {
                        Operand::Vector { reg, dwords } if dword < *dwords as usize => {
                            inst.read(Reg::V((*reg as usize + dword) as u8))
                        }
                        Operand::Scalar { code, dwords } if dword < *dwords as usize => {
                            inst.read(Reg::S((*code as usize + dword) as u8))
                        }
                        _ => None,
                    };
                    pairs.push((w, src_v));
                }
            } else if let Some(w) = primary_write(inst) {
                pairs.push((w, None));
            }
            for (w, pair_src) in pairs {
                let Some(phi_v) = find_updated_header_phi(ir, w, header, loop_blocks) else {
                    continue;
                };
                if tmax_phi == Some(phi_v) {
                    continue;
                }
                let assigned = if pair_src.is_some() {
                    pair_src
                } else {
                    match (inst.name(), &inst.fields) {
                        ("v_mov_b32", Fields::Valu(v)) if v.src.len() == 1 => {
                            read_op(inst, &v.src[0])
                        }
                        ("v_cndmask_b32", Fields::Valu(v)) if v.src.len() >= 2 => {
                            let s0 = read_op(inst, &v.src[0]);
                            let s1 = read_op(inst, &v.src[1]);
                            if s0.and_then(|x| ir.trace_to_header_phi(x, header, loop_blocks))
                                == Some(phi_v)
                            {
                                s1
                            } else {
                                s0
                            }
                        }
                        _ => Some(w),
                    }
                };
                let Some(a) = assigned else { continue };
                if leaf.cur_tri_vals.contains(&a) || leaf.cur_tri_vals.contains(&ir.strip_mov(a)) {
                    hit_tri_phi = Some(phi_v);
                } else if leaf.cur_inst_vals.contains(&a)
                    || leaf.cur_inst_vals.contains(&ir.strip_mov(a))
                {
                    hit_inst_phi = Some(phi_v);
                } else if cand_u.is_some_and(|u| a == u || w == u) {
                    hit_u_phi = Some(phi_v);
                } else if cand_v.is_some_and(|vv| a == vv || w == vv) {
                    hit_v_phi = Some(phi_v);
                } else if cand_ff.is_some_and(|ff| a == ff || w == ff) {
                    hit_ff_phi = Some(phi_v);
                }
            }
        }

        let mut hit_and_cb_blocks = HashSet::from([tri_block, search_blk]);
        if let Some(ab) = tri_accept_block {
            hit_and_cb_blocks.insert(ab);
        }
        return Ok(TriHitInfo {
            tmin,
            accept_first_hit: opaque_sets_state_zero,
            cull_non_opaque,
            cull_opaque,
            hit_tri_phi,
            hit_inst_phi,
            hit_u_phi,
            hit_v_phi,
            hit_ff_phi,
            callback: None,
            flags_phi,
            hit_and_cb_blocks,
            bvh_tri_setup_sites: HashSet::new(),
        });
    }

    let ni = nonop_idx.unwrap();
    let (cb_kind, tri_merge_block, cb_inst_sites) = if predicated_nonop {
        let blk = &ir.blocks[search_blk];
        if let Some(end) = (ni + 1..blk.insts.len()).find(|&i| {
            let inst = &blk.insts[i];
            matches!(inst.name(), "s_mov_b32" | "s_mov_b64")
                && inst.writes.iter().any(|&(r, _)| r == Reg::S(EXEC))
        }) {
            let sites: Vec<Site> = (0..end).map(|i| (search_blk, i)).collect();
            (
                RawCallbackKind::Inline {
                    block: search_blk,
                    start: 0,
                    end,
                },
                search_blk,
                sites,
            )
        } else if let Terminator::Jump(merge_block) = blk.term
            && loop_blocks.contains(&merge_block)
        {
            let end = blk.insts.len();
            let sites: Vec<Site> = (0..end).map(|i| (search_blk, i)).collect();
            (
                RawCallbackKind::Inline {
                    block: search_blk,
                    start: 0,
                    end,
                },
                merge_block,
                sites,
            )
        } else {
            return Err("cannot find exec restore ending predicated inline non-opaque callback".to_owned());
        }
    } else {
        extract_callback_region(ir, search_blk, ni, loop_blocks)?
    };
    if cb_inst_sites
        .iter()
        .any(|&s| ir.inst(s).name() == "s_getpc_b64")
    {
        return Err("callback contains s_getpc_b64".to_owned());
    }

    let mut hit_tri_phi = None;
    let mut hit_inst_phi = None;
    let mut hit_u_phi = None;
    let mut hit_v_phi = None;
    let mut hit_ff_phi = None;

    let merge_start = match &cb_kind {
        RawCallbackKind::Blocks { .. } => 0,
        RawCallbackKind::Inline { block, end, .. } => {
            if tri_merge_block == *block {
                *end
            } else {
                0
            }
        }
    };

    let mut commit_decision = None;
    let mut abort_on_commit = false;

    let tmax_old = tmax_in_tri.or(tmax_phi).unwrap_or(v_t);
    let mut committed_tri_old = None;
    let mut committed_inst_old = None;
    let mut committed_u_old = None;
    let mut committed_v_old = None;
    let mut committed_ff_old = None;

    for &site in cb_inst_sites.iter().rev() {
        let inst = ir.inst(site);
        if inst.name() != "v_cndmask_b32" {
            continue;
        }
        let Fields::Valu(v) = &inst.fields else {
            continue;
        };
        if v.src.len() < 3 {
            continue;
        }
        let s0 = read_op(inst, &v.src[0]);
        let s1 = read_op(inst, &v.src[1]);
        let Some(mask_val) = read_op(inst, &v.src[2]) else {
            continue;
        };
        let s0_is_t = s0 == Some(v_t);
        let s1_is_t = s1 == Some(v_t);
        let s0_is_old = s0.is_some_and(|x| x == tmax_old || is_tmax_val(x));
        let s1_is_old = s1.is_some_and(|x| x == tmax_old || is_tmax_val(x));
        if (s1_is_t && s0_is_old) || (s0_is_t && s1_is_old) {
            let invert = s0_is_t;
            commit_decision = Some(RawCommitDecision::Mask {
                mask_val,
                site,
                invert,
            });
            break;
        }
    }

    let commit_decision = match commit_decision {
        Some(d) => d,
        None => {
            let direct_t = ir.blocks[tri_merge_block].insts[merge_start..]
                .iter()
                .any(|inst| {
                    inst.name() == "v_mov_b32"
                        && matches!(&inst.fields, Fields::Valu(v)
                            if v.src.len() == 1 && read_op(inst, &v.src[0]) == Some(v_t))
                });
            if direct_t {
                RawCommitDecision::Always
            } else {
                RawCommitDecision::Never
            }
        }
    };

    if let RawCommitDecision::Mask {
        mask_val, invert, ..
    } = commit_decision
    {
        for &site in &cb_inst_sites {
            let inst = ir.inst(site);
            if inst.name() != "v_cndmask_b32" {
                continue;
            }
            let Fields::Valu(v) = &inst.fields else {
                continue;
            };
            if v.src.len() < 3 || read_op(inst, &v.src[2]) != Some(mask_val) {
                continue;
            }
            let (old_op, new_op) = if !invert {
                (&v.src[0], &v.src[1])
            } else {
                (&v.src[1], &v.src[0])
            };
            if const_u32(old_op) == Some(3) && const_u32(new_op) == Some(0) {
                abort_on_commit = true;
                continue;
            }
            let Some(old_v) = read_op(inst, old_op) else {
                continue;
            };
            let Some(new_v) = read_op(inst, new_op) else {
                continue;
            };
            let Some(phi_v) = ir.trace_to_header_phi(old_v, header, loop_blocks) else {
                continue;
            };
            if tmax_phi == Some(phi_v) {
                continue;
            }
            let new_stripped = ir.strip_mov(new_v);
            if leaf.cur_tri_vals.contains(&new_v) || leaf.cur_tri_vals.contains(&new_stripped) {
                hit_tri_phi = Some(phi_v);
                committed_tri_old = Some(old_v);
            } else if leaf.cur_inst_vals.contains(&new_v)
                || leaf.cur_inst_vals.contains(&new_stripped)
            {
                hit_inst_phi = Some(phi_v);
                committed_inst_old = Some(old_v);
            } else if cand_u.is_some_and(|u| is_same_or_phi_copy_of(ir, new_v, u, loop_blocks)) {
                hit_u_phi = Some(phi_v);
                committed_u_old = Some(old_v);
            } else if cand_v.is_some_and(|vv| is_same_or_phi_copy_of(ir, new_v, vv, loop_blocks)) {
                hit_v_phi = Some(phi_v);
                committed_v_old = Some(old_v);
            } else if cand_ff.is_some_and(|ff| is_same_or_phi_copy_of(ir, new_v, ff, loop_blocks))
            {
                hit_ff_phi = Some(phi_v);
                committed_ff_old = Some(old_v);
            }
        }
    }

    for inst in &ir.blocks[tri_merge_block].insts[merge_start..] {
        let mut pairs: Vec<(Value, Value)> = Vec::new();
        match (inst.name(), &inst.fields) {
            ("v_mov_b32", Fields::Valu(v)) if v.src.len() == 1 => {
                if let (Some(w), Some(src_v)) = (primary_write(inst), read_op(inst, &v.src[0])) {
                    pairs.push((w, src_v));
                }
            }
            ("v_lshrrev_b64", Fields::Valu(v))
                if v.src.len() >= 2 && const_u32(&v.src[0]) == Some(0) =>
            {
                for (dword, &(_, w)) in inst.writes.iter().enumerate() {
                    let src_v = match &v.src[1] {
                        Operand::Vector { reg, dwords } if dword < *dwords as usize => {
                            inst.read(Reg::V((*reg as usize + dword) as u8))
                        }
                        Operand::Scalar { code, dwords } if dword < *dwords as usize => {
                            inst.read(Reg::S((*code as usize + dword) as u8))
                        }
                        _ => None,
                    };
                    if let Some(sv) = src_v {
                        pairs.push((w, sv));
                    }
                }
            }
            _ => continue,
        }
        for (w, src_v) in pairs {
            let Some(phi_v) = find_updated_header_phi(ir, w, header, loop_blocks) else {
                continue;
            };
            if tmax_phi == Some(phi_v) {
                continue;
            }
            let check_val = |x: Value| {
                let xs = ir.strip_mov(x);
                if leaf.cur_tri_vals.contains(&x) || leaf.cur_tri_vals.contains(&xs) {
                    return Some(0u8);
                }
                if leaf.cur_inst_vals.contains(&x) || leaf.cur_inst_vals.contains(&xs) {
                    return Some(1u8);
                }
                if cand_u.is_some_and(|u| is_same_or_phi_copy_of(ir, x, u, loop_blocks)) {
                    return Some(2u8);
                }
                if cand_v.is_some_and(|vv| is_same_or_phi_copy_of(ir, x, vv, loop_blocks)) {
                    return Some(3u8);
                }
                if cand_ff.is_some_and(|ff| is_same_or_phi_copy_of(ir, x, ff, loop_blocks)) {
                    return Some(4u8);
                }
                None
            };
            let mut kind = check_val(src_v);
            if kind.is_none()
                && let Some(&(pb, pi)) = ir.def_phi.get(&src_v)
                && pb == tri_merge_block
            {
                for &arg in &ir.blocks[pb].phis[pi].args {
                    if let Some(k) = check_val(arg) {
                        kind = Some(k);
                        break;
                    }
                }
            }
            match kind {
                Some(0) => {
                    hit_tri_phi.get_or_insert(phi_v);
                }
                Some(1) => {
                    hit_inst_phi.get_or_insert(phi_v);
                }
                Some(2) => {
                    hit_u_phi.get_or_insert(phi_v);
                }
                Some(3) => {
                    hit_v_phi.get_or_insert(phi_v);
                }
                Some(4) => {
                    hit_ff_phi.get_or_insert(phi_v);
                }
                _ => {}
            }
        }
    }

    let cb_block_set: HashSet<usize> = match &cb_kind {
        RawCallbackKind::Blocks { blocks, .. } => blocks.iter().copied().collect(),
        RawCallbackKind::Inline { block, .. } => HashSet::from([*block]),
    };
    let cb_site_set: HashSet<Site> = cb_inst_sites.iter().copied().collect();
    let mut prebound_lanes: Vec<(Value, PreboundLane)> = Vec::new();
    let mut seen_lanes: HashSet<Value> = HashSet::new();
    for &site in &cb_inst_sites {
        let inst = ir.inst(site);
        for &(reg, rv) in &inst.reads {
            if !matches!(reg, Reg::S(c) if c != EXEC && c != EXEC + 1) {
                continue;
            }
            if !ex.masks.contains_key(&rv) {
                continue;
            }
            if !seen_lanes.insert(rv) {
                continue;
            }
            if let Some(&def_site) = ir.def_inst.get(&rv)
                && loop_blocks.contains(&def_site.0)
                && !cb_site_set.contains(&def_site)
            {
                let val = eval_pre_callback_lane_bit(
                    ir,
                    def_site,
                    inv_d,
                    v_t,
                    tmax_phi,
                    header,
                    loop_blocks,
                );
                prebound_lanes.push((rv, val));
            }
        }
    }

    let mut cand_flags_set: HashSet<Value> = HashSet::new();
    for root in flags_vals_roots {
        cand_flags_set.extend(expand_forward_in_loop(ir, root, header, loop_blocks));
    }

    let mut already_bound: HashSet<Value> = HashSet::new();
    already_bound.insert(v_t);
    already_bound.insert(inv_d);
    already_bound.insert(tmax_old);
    for v in [
        cand_u,
        cand_v,
        cand_ff,
        committed_tri_old,
        committed_inst_old,
        committed_u_old,
        committed_v_old,
        committed_ff_old,
        tmax_phi,
        hit_tri_phi,
        hit_inst_phi,
        hit_u_phi,
        hit_v_phi,
        hit_ff_phi,
        flags_phi,
    ]
    .into_iter()
    .flatten()
    {
        already_bound.insert(v);
    }
    already_bound.extend(leaf.cur_tri_vals.iter().copied());
    already_bound.extend(leaf.cur_inst_vals.iter().copied());
    already_bound.extend(cand_flags_set.iter().copied());

    let mut forwarded_in_loop_vals = Vec::new();
    let mut seen_fwd = HashSet::new();
    for &site in &cb_inst_sites {
        let inst = ir.inst(site);
        for &(reg, rv) in &inst.reads {
            if matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1)
                || reg == Reg::Scc
                || ex.masks.contains_key(&rv)
                || ex.highs.contains_key(&rv)
                || already_bound.contains(&rv)
            {
                continue;
            }
            if !seen_fwd.insert(rv) {
                continue;
            }
            let is_inner_phi = ir.def_phi.get(&rv).is_some_and(|&(pb, _)| {
                loop_blocks.contains(&pb)
                    && pb != header
                    && (!cb_block_set.contains(&pb)
                        || matches!(cb_kind, RawCallbackKind::Inline { .. }))
            });
            if !is_inner_phi {
                continue;
            }
            if let Some((src_v, _)) = ir.trace_ray_input(rv, header, loop_blocks)
                && src_v != rv
                && !already_bound.contains(&src_v)
            {
                forwarded_in_loop_vals.push((rv, src_v));
            }
        }
    }

    let callback = RawCallback {
        kind: cb_kind,
        cand_t: v_t,
        cand_inv_d: Some(inv_d),
        cand_u,
        cand_v,
        cand_ff,
        cand_tris: leaf.cur_tri_vals.iter().copied().collect(),
        cand_insts: leaf.cur_inst_vals.iter().copied().collect(),
        cand_flags: cand_flags_set.into_iter().collect(),
        cand_flag_init: if predicated_nonop { 0x20 } else { 0 },
        committed_t_old: tmax_old,
        committed_tri_old,
        committed_inst_old,
        committed_u_old,
        committed_v_old,
        committed_ff_old,
        commit_decision,
        abort_on_commit,
        prebound_lanes,
        forwarded_in_loop_vals,
    };

    let mut hit_and_cb_blocks = HashSet::from([tri_block, search_blk, tri_merge_block]);
    if let Some(ab) = tri_accept_block {
        hit_and_cb_blocks.insert(ab);
    }
    hit_and_cb_blocks.extend(cb_block_set.iter().copied());

    let mut bvh_tri_setup_sites = HashSet::new();
    if !opaque_sets_state_zero {
        for i in 0..ir.blocks[tri_block].insts.len() {
            let s = (tri_block, i);
            if !cb_site_set.contains(&s) && (tri_block != tri_merge_block || i < merge_start) {
                bvh_tri_setup_sites.insert(s);
            }
        }
        for i in 0..scan_end {
            let s = (search_blk, i);
            if !cb_site_set.contains(&s) && (search_blk != tri_merge_block || i < merge_start) {
                bvh_tri_setup_sites.insert(s);
            }
        }
    }

    Ok(TriHitInfo {
        tmin,
        accept_first_hit: opaque_sets_state_zero,
        cull_non_opaque: false,
        cull_opaque: false,
        hit_tri_phi,
        hit_inst_phi,
        hit_u_phi,
        hit_v_phi,
        hit_ff_phi,
        callback: Some(callback),
        flags_phi,
        hit_and_cb_blocks,
        bvh_tri_setup_sites,
    })
}

fn is_same_or_phi_copy_of(
    ir: &SsaProg,
    start: Value,
    target: Value,
    loop_blocks: &HashSet<usize>,
) -> bool {
    let mut visited = HashSet::new();
    let mut work = vec![start];
    let mut saw_target = false;
    while let Some(v) = work.pop() {
        let vs = ir.strip_mov(v);
        if vs == target {
            saw_target = true;
            continue;
        }
        if !visited.insert(vs) {
            continue;
        }
        if let Some(&(pb, pi)) = ir.def_phi.get(&vs)
            && loop_blocks.contains(&pb)
        {
            for &arg in &ir.blocks[pb].phis[pi].args {
                if arg.0 != u32::MAX && arg != vs {
                    work.push(arg);
                }
            }
        } else {
            return false;
        }
    }
    saw_target
}

fn eval_pre_callback_lane_bit(
    ir: &SsaProg,
    site: Site,
    inv_d: Value,
    v_t: Value,
    tmax_phi: Option<Value>,
    header: usize,
    loop_blocks: &HashSet<usize>,
) -> PreboundLane {
    let inst = ir.inst(site);
    let name = inst.name();
    let Fields::Valu(v) = &inst.fields else {
        return PreboundLane::Const(true);
    };
    let s0 = v.src.first().and_then(|o| read_op(inst, o));
    let s1 = v.src.get(1).and_then(|o| read_op(inst, o));
    let c0 = v.src.first().and_then(const_u32);
    let c1 = v.src.get(1).and_then(const_u32);
    let is_tmax_val = |x: Value| {
        tmax_phi.is_some() && ir.trace_to_header_phi(x, header, loop_blocks) == tmax_phi
    };
    match name {
        "v_cmp_lt_f32" if c0 == Some(0) && s1 == Some(inv_d) => PreboundLane::CandFrontFace,
        "v_cmpx_eq_u32"
        | "v_cmpx_eq_i32"
        | "v_cmpx_gt_u32"
        | "v_cmpx_ne_u32"
        | "v_cmpx_ne_i32"
        | "v_cmp_ne_u32"
        | "v_cmp_ne_i32" => PreboundLane::Const(true),
        "v_cmp_lt_i32" if c0 == Some(u32::MAX) => PreboundLane::Const(true),
        "v_cmp_ge_i32" if c1 == Some(0) => PreboundLane::Const(true),
        "v_cmp_gt_i32" => PreboundLane::Const(false),
        "v_cmp_gt_f32" => {
            if c0 == Some(0) && s1 == Some(v_t) {
                PreboundLane::Const(false)
            } else {
                PreboundLane::Const(true)
            }
        }
        "v_cmp_le_f32" => {
            if c0 == Some(0) && s1 == Some(v_t) {
                PreboundLane::Const(true)
            } else {
                PreboundLane::Const(false)
            }
        }
        "v_cmp_lt_f32" => {
            if s0 == Some(v_t) && s1.is_some_and(is_tmax_val) {
                PreboundLane::Const(true)
            } else {
                PreboundLane::Const(false)
            }
        }
        "v_cmp_ge_f32" => {
            if s0 == Some(v_t) && s1.is_some_and(is_tmax_val) {
                PreboundLane::Const(false)
            } else if c1 == Some(0) || s0 == Some(v_t) {
                PreboundLane::Const(true)
            } else {
                PreboundLane::Const(false)
            }
        }
        _ => PreboundLane::Const(true),
    }
}

fn feeds_latch_state_check(ir: &SsaProg, start: Value, loop_blocks: &HashSet<usize>) -> bool {
    let mut seen = HashSet::new();
    let mut work = vec![start];
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                if !loop_blocks.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                if matches!(
                    ui.name(),
                    "v_cmpx_ne_u32" | "v_cmp_ne_u32" | "v_cmpx_ne_i32" | "v_cmp_ne_i32"
                )
                    && matches!(&ui.fields, Fields::Valu(val)
                        if val.src.len() >= 2 && const_u32(&val.src[0]) == Some(3))
                {
                    return true;
                }
                if matches!(ui.name(), "v_mov_b32" | "v_cndmask_b32")
                    && let Some(w) = primary_write(ui)
                {
                    work.push(w);
                }
            }
        }
        if let Some(puses) = ir.phi_uses.get(&v) {
            for &(pb, pi) in puses {
                if loop_blocks.contains(&pb) {
                    work.push(ir.blocks[pb].phis[pi].value);
                }
            }
        }
    }
    false
}

fn find_updated_header_phi(
    ir: &SsaProg,
    start: Value,
    header: usize,
    loop_blocks: &HashSet<usize>,
) -> Option<Value> {
    let mut seen = HashSet::new();
    let mut work = vec![start];
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        if let Some(puses) = ir.phi_uses.get(&v) {
            for &(pb, pi) in puses {
                if pb == header {
                    return Some(ir.blocks[pb].phis[pi].value);
                }
                if loop_blocks.contains(&pb) {
                    work.push(ir.blocks[pb].phis[pi].value);
                }
            }
        }
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                if !loop_blocks.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                if matches!(ui.name(), "v_mov_b32" | "v_cndmask_b32")
                    && let Some(w) = primary_write(ui)
                {
                    work.push(w);
                }
            }
        }
    }
    None
}

fn extract_callback_region(
    ir: &SsaProg,
    search_blk: usize,
    ni: usize,
    loop_blocks: &HashSet<usize>,
) -> Result<(RawCallbackKind, usize, Vec<Site>), String> {
    let blk = &ir.blocks[search_blk];

    if ni + 1 == blk.insts.len()
        && let Terminator::Branch {
            cond_op: "s_cbranch_execz",
            taken: merge_block,
            not_taken: cb_entry,
        } = blk.term
    {
        if !loop_blocks.contains(&cb_entry) || !loop_blocks.contains(&merge_block) {
            return Err("callback entry or merge outside loop".to_owned());
        }
        let mut cb_set = HashSet::new();
        let mut work = vec![cb_entry];
        while let Some(b) = work.pop() {
            if b == merge_block || !cb_set.insert(b) {
                continue;
            }
            if !loop_blocks.contains(&b) {
                return Err(format!("callback block B{b} escapes loop"));
            }
            match ir.blocks[b].term {
                Terminator::Jump(t) => work.push(t),
                Terminator::Branch {
                    taken, not_taken, ..
                } => {
                    work.push(taken);
                    work.push(not_taken);
                }
                _ => return Err(format!("callback block B{b} has unsupported terminator")),
            }
        }
        let mut blocks: Vec<usize> = cb_set.into_iter().collect();
        blocks.sort_by_key(|&b| ir.rpo[b]);
        let mut sites = Vec::new();
        for &b in &blocks {
            for i in 0..ir.blocks[b].insts.len() {
                sites.push((b, i));
            }
        }
        return Ok((
            RawCallbackKind::Blocks {
                blocks,
                merge_block,
            },
            merge_block,
            sites,
        ));
    }

    if ni + 1 == blk.insts.len()
        && let Terminator::Jump(cb_entry) = blk.term
        && loop_blocks.contains(&cb_entry)
    {
        let saved_reg = blk.insts[..ni].iter().rev().find_map(|ins| {
            if matches!(
                ins.name(),
                "s_mov_b32" | "s_mov_b64" | "s_and_saveexec_b32" | "s_and_saveexec_b64"
            ) && ins.reads.iter().any(|&(r, _)| r == Reg::S(EXEC))
            {
                ins.writes.iter().find_map(|&(r, _)| match r {
                    Reg::S(sr) if sr != EXEC && sr != EXEC + 1 => Some(sr),
                    _ => None,
                })
            } else {
                None
            }
        });
        if let Some(saved_sr) = saved_reg {
            let is_restore_block = |b: usize| -> bool {
                ir.blocks[b].insts.iter().any(|ins| {
                    matches!(ins.name(), "s_mov_b32" | "s_mov_b64")
                        && ins.writes.iter().any(|&(r, _)| r == Reg::S(EXEC))
                        && ins.reads.iter().any(|&(r, _)| r == Reg::S(saved_sr))
                })
            };
            let mut merge_found: Option<usize> = None;
            let mut cb_set = HashSet::new();
            let mut work = vec![cb_entry];
            let mut ok = true;
            while let Some(b) = work.pop() {
                if !loop_blocks.contains(&b) {
                    ok = false;
                    break;
                }
                if is_restore_block(b) {
                    match merge_found {
                        None => merge_found = Some(b),
                        Some(prev) if prev == b => {}
                        Some(_) => {
                            ok = false;
                            break;
                        }
                    }
                    continue;
                }
                if !cb_set.insert(b) {
                    continue;
                }
                match ir.blocks[b].term {
                    Terminator::Jump(t) => work.push(t),
                    Terminator::Branch {
                        taken, not_taken, ..
                    } => {
                        work.push(taken);
                        work.push(not_taken);
                    }
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok
                && let Some(merge_block) = merge_found
                && !cb_set.is_empty()
            {
                let mut blocks: Vec<usize> = cb_set.into_iter().collect();
                blocks.sort_by_key(|&b| ir.rpo[b]);
                let mut sites = Vec::new();
                for &b in &blocks {
                    for i in 0..ir.blocks[b].insts.len() {
                        sites.push((b, i));
                    }
                }
                return Ok((
                    RawCallbackKind::Blocks {
                        blocks,
                        merge_block,
                    },
                    merge_block,
                    sites,
                ));
            }
        }
    }

    let end = (ni + 1..blk.insts.len())
        .find(|&i| {
            let inst = &blk.insts[i];
            matches!(inst.name(), "s_mov_b32" | "s_mov_b64")
                && inst.writes.iter().any(|&(r, _)| r == Reg::S(EXEC))
        })
        .ok_or("cannot find exec restore ending inline non-opaque callback")?;
    let sites: Vec<Site> = (ni + 1..end).map(|i| (search_blk, i)).collect();
    Ok((
        RawCallbackKind::Inline {
            block: search_blk,
            start: ni + 1,
            end,
        },
        search_blk,
        sites,
    ))
}

pub(super) fn raw_callback_sites(ir: &SsaProg, cb: &RawCallback) -> Vec<Site> {
    match &cb.kind {
        RawCallbackKind::Blocks { blocks, .. } => blocks
            .iter()
            .flat_map(|&b| (0..ir.blocks[b].insts.len()).map(move |i| (b, i)))
            .collect(),
        RawCallbackKind::Inline { block, start, end } => {
            (*start..*end).map(|i| (*block, i)).collect()
        }
    }
}

fn is_lane_mask_only_read(ex: &ExecInfo, inst: &SsaInst, reg: Reg, val: Value) -> bool {
    if !ex.masks.contains_key(&val) && !ex.highs.contains_key(&val) {
        return false;
    }
    let name = inst.name();
    if matches!(
        name,
        "v_cndmask_b32" | "v_add_co_ci_u32" | "v_sub_co_ci_u32" | "v_subrev_co_ci_u32"
    ) && let Fields::Valu(v) = &inst.fields
        && let Some(op) = v.src.get(2)
        && matches!((*op, reg), (Operand::Scalar { code, dwords }, Reg::S(q)) if q >= code && q < code + dwords)
    {
        return true;
    }
    if matches!(
        name,
        "s_mov_b32"
            | "s_mov_b64"
            | "s_and_b32"
            | "s_and_b64"
            | "s_or_b32"
            | "s_or_b64"
            | "s_xor_b32"
            | "s_xor_b64"
            | "s_andn2_b32"
            | "s_andn2_b64"
            | "s_orn2_b32"
            | "s_orn2_b64"
            | "s_nand_b32"
            | "s_nand_b64"
            | "s_nor_b32"
            | "s_nor_b64"
            | "s_xnor_b32"
            | "s_xnor_b64"
            | "s_not_b32"
            | "s_not_b64"
            | "s_and_saveexec_b32"
            | "s_and_saveexec_b64"
            | "s_or_saveexec_b32"
            | "s_or_saveexec_b64"
            | "s_xor_saveexec_b32"
            | "s_xor_saveexec_b64"
            | "s_andn2_saveexec_b32"
            | "s_andn2_saveexec_b64"
            | "s_andn2_wrexec_b32"
            | "s_andn2_wrexec_b64"
            | "s_cselect_b32"
            | "s_cselect_b64"
            | "s_wqm_b32"
            | "s_wqm_b64"
    ) {
        let all_mask_writes = inst.writes.iter().all(|&(r, w)| {
            matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1)
                || r == Reg::Scc
                || ex.masks.contains_key(&w)
                || ex.highs.contains_key(&w)
        });
        if all_mask_writes {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ClauseSet(Vec<(Bool, bool)>);

impl ClauseSet {
    fn from_pair(a: Bool, b: Bool) -> Self {
        let mut v = Vec::with_capacity(2);
        if a != Bool::TRUE {
            v.push((a, true));
        }
        if b != Bool::TRUE && b != a {
            v.push((b, true));
        }
        Self(v)
    }

    fn with_lit(&self, b: Bool, pol: bool) -> Self {
        if b == Bool::TRUE && pol {
            return self.clone();
        }
        if self.0.contains(&(b, pol)) || self.0.len() >= 12 {
            return self.clone();
        }
        let mut v = self.0.clone();
        v.push((b, pol));
        Self(v)
    }

    fn meets_with(&self, bdd: &Bdd, extra: &[(Bool, bool)], meets: &mut Meets) -> bool {
        let mut all = Vec::with_capacity(self.0.len() + extra.len());
        all.extend_from_slice(&self.0);
        for &(b, p) in extra {
            if !(b == Bool::TRUE && p) {
                all.push((b, p));
            }
        }
        if all.is_empty() {
            return true;
        }
        bdd.sat_cached(&all, meets)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ObsState {
    Disj(Vec<ClauseSet>),
    Any,
}

impl ObsState {
    fn single(cs: ClauseSet) -> Self {
        if cs.0.is_empty() {
            Self::Any
        } else {
            Self::Disj(vec![cs])
        }
    }

    fn merge_clause(&mut self, cs: ClauseSet) -> bool {
        if cs.0.is_empty() {
            if matches!(self, Self::Any) {
                return false;
            }
            *self = Self::Any;
            return true;
        }
        match self {
            Self::Any => false,
            Self::Disj(sets) => {
                if sets.contains(&cs) {
                    return false;
                }
                if sets.len() >= 16 {
                    *self = Self::Any;
                    return true;
                }
                sets.push(cs);
                true
            }
        }
    }
}

/// The live-out values, the raw accumulators and the two value sets they come with.
type LiveOuts = (Vec<(Value, LiveOutKind)>, Vec<RawAccumulator>, HashSet<Value>, HashSet<Value>);

fn compute_live_outside(
    ir: &SsaProg,
    ex: &ExecInfo,
    loop_blocks: &HashSet<usize>,
    other_skipped: &HashSet<usize>,
    other_dead_sites: &HashSet<Site>,
    other_seeds: &[(Value, usize)],
    meets: &mut Meets,
) -> HashSet<Value> {
    let mut relevant: HashSet<Value> = HashSet::new();
    let mut fwd_work: Vec<Value> = Vec::new();
    let mut push_rel = |v: Value| {
        if relevant.insert(v) {
            fwd_work.push(v);
        }
    };
    for &b in loop_blocks {
        for phi in &ir.blocks[b].phis {
            if !matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                push_rel(phi.value);
            }
        }
        for inst in &ir.blocks[b].insts {
            for &(r, w) in &inst.writes {
                if !matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1) && r != Reg::Scc {
                    push_rel(w);
                }
            }
        }
    }
    while let Some(u) = fwd_work.pop() {
        if let Some(puses) = ir.phi_uses.get(&u) {
            for &(pb, pi) in puses {
                if loop_blocks.contains(&pb) || ir.rpo[pb] == usize::MAX {
                    continue;
                }
                let pv = ir.blocks[pb].phis[pi].value;
                if ex.masks.contains_key(&pv) || ex.highs.contains_key(&pv) {
                    continue;
                }
                if relevant.insert(pv) {
                    fwd_work.push(pv);
                }
            }
        }
        if let Some(ouses) = ir.old_dst_uses.get(&u) {
            for &site in ouses {
                if loop_blocks.contains(&site.0) || ir.rpo[site.0] == usize::MAX {
                    continue;
                }
                if ex.guards[site.0][site.1].is_none() {
                    continue;
                }
                let inst = ir.inst(site);
                for &(wreg, wval) in &inst.writes {
                    if inst.old_dst(wreg) == Some(u) && relevant.insert(wval) {
                        fwd_work.push(wval);
                    }
                }
            }
        }
    }

    let mut obs: HashMap<Value, ObsState> = HashMap::new();
    let mut work: Vec<Value> = Vec::new();
    let mark = |obs: &mut HashMap<Value, ObsState>,
                work: &mut Vec<Value>,
                val: Value,
                cs: ClauseSet| {
        if !relevant.contains(&val) {
            return;
        }
        match obs.get_mut(&val) {
            None => {
                obs.insert(val, ObsState::single(cs));
                work.push(val);
            }
            Some(prev) => {
                if prev.merge_clause(cs) {
                    work.push(val);
                }
            }
        }
    };

    for &(sv, sb) in other_seeds {
        if relevant.contains(&sv) && !loop_blocks.contains(&sb) && ir.rpo[sb] != usize::MAX {
            mark(
                &mut obs,
                &mut work,
                sv,
                ClauseSet::from_pair(ex.reach[sb], Bool::TRUE),
            );
        }
    }
    for &val in &relevant {
        let Some(uses) = ir.inst_uses.get(&val) else {
            continue;
        };
        for &(b, i) in uses {
            if loop_blocks.contains(&b)
                || other_skipped.contains(&b)
                || ir.rpo[b] == usize::MAX
                || other_dead_sites.contains(&(b, i))
            {
                continue;
            }
            let inst = &ir.blocks[b].insts[i];
            if matches!(inst.name(), "s_mov_b32" | "s_mov_b64")
                && inst
                    .writes
                    .iter()
                    .all(|&(r, _)| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1))
            {
                continue;
            }
            let guard = ex.guards[b][i].unwrap_or(Bool::TRUE);
            for &(reg, rv) in &inst.reads {
                if rv != val {
                    continue;
                }
                if matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1) || reg == Reg::Scc {
                    continue;
                }
                if is_lane_mask_only_read(ex, inst, reg, val) {
                    continue;
                }
                mark(&mut obs, &mut work, val, ClauseSet::from_pair(guard, Bool::TRUE));
            }
        }
    }

    while let Some(v) = work.pop() {
        let Some(v_obs) = obs.get(&v).cloned() else {
            continue;
        };
        if ir.def_block.get(&v).is_some_and(|b| loop_blocks.contains(b)) {
            continue;
        }
        if let Some(&(pb, pi)) = ir.def_phi.get(&v) {
            let block = &ir.blocks[pb];
            let phi = &block.phis[pi];
            if ex.masks.contains_key(&v) || ex.highs.contains_key(&v) {
                continue;
            }
            for (&pred, &arg) in block.preds.iter().zip(&phi.args) {
                if ir.rpo[pred] == usize::MAX || arg.0 == u32::MAX {
                    continue;
                }
                let mut edge_extra = Vec::with_capacity(1);
                match ir.blocks[pred].term {
                    Terminator::Branch {
                        cond_op: "s_cbranch_execz",
                        taken,
                        not_taken,
                    } if taken == pb && not_taken != pb => {
                        if ex.out_exec[pred] != Bool::FALSE {
                            edge_extra.push((ex.out_exec[pred], false));
                        }
                    }
                    Terminator::Branch {
                        cond_op: "s_cbranch_execnz",
                        taken,
                        not_taken,
                    } if not_taken == pb && taken != pb && ex.out_exec[pred] != Bool::FALSE => {
                        edge_extra.push((ex.out_exec[pred], false));
                    }
                    _ => {}
                }
                let forward = ir.rpo[pred] < ir.rpo[pb];
                match &v_obs {
                    ObsState::Any => {
                        if edge_extra.is_empty() || ex.bdd.sat_cached(&edge_extra, meets) {
                            mark(&mut obs, &mut work, arg, ClauseSet(edge_extra));
                        }
                    }
                    ObsState::Disj(sets) => {
                        for cs in sets {
                            if !cs.meets_with(&ex.bdd, &edge_extra, meets) {
                                continue;
                            }
                            let prop = if forward {
                                cs.clone()
                            } else {
                                ClauseSet(edge_extra.clone())
                            };
                            mark(&mut obs, &mut work, arg, prop);
                        }
                    }
                }
            }
        } else if let Some(&site) = ir.def_inst.get(&v) {
            let Some(def_g) = ex.guards[site.0][site.1] else {
                continue;
            };
            let inst = ir.inst(site);
            let mut old_vals = Vec::new();
            for &(wreg, wval) in &inst.writes {
                if wval == v
                    && let Some(old_v) = inst.old_dst(wreg)
                    && inst.read(wreg) != Some(old_v)
                {
                    old_vals.push(old_v);
                }
            }
            if old_vals.is_empty() {
                continue;
            }
            match &v_obs {
                ObsState::Any => {
                    let cs = ClauseSet(vec![(def_g, false)]);
                    for old_v in old_vals {
                        mark(&mut obs, &mut work, old_v, cs.clone());
                    }
                }
                ObsState::Disj(sets) => {
                    for cs in sets {
                        if !cs.meets_with(&ex.bdd, &[(def_g, false)], meets) {
                            continue;
                        }
                        let next_cs = cs.with_lit(def_g, false);
                        for &old_v in &old_vals {
                            mark(&mut obs, &mut work, old_v, next_cs.clone());
                        }
                    }
                }
            }
        }
    }

    obs.into_keys().collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn classify_live_outs(
    ir: &SsaProg,
    ex: &ExecInfo,
    header: usize,
    _latch: usize,
    _exit: usize,
    loop_blocks: &HashSet<usize>,
    other_skipped: &HashSet<usize>,
    other_dead_sites: &HashSet<Site>,
    other_seeds: &[(Value, usize)],
    tmax_phi: Option<Value>,
    tri: &TriHitInfo,
    meets: &mut Meets,
) -> Result<LiveOuts, String> {
    let live_outside = compute_live_outside(
        ir,
        ex,
        loop_blocks,
        other_skipped,
        other_dead_sites,
        other_seeds,
        meets,
    );

    let mut live_out_vals: BTreeSet<Value> = BTreeSet::new();
    for &b in loop_blocks {
        for phi in &ir.blocks[b].phis {
            if matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                continue;
            }
            if live_outside.contains(&phi.value) {
                live_out_vals.insert(phi.value);
            }
        }
        for inst in &ir.blocks[b].insts {
            for &(r, w) in &inst.writes {
                if matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1) || r == Reg::Scc {
                    continue;
                }
                if live_outside.contains(&w) {
                    live_out_vals.insert(w);
                }
            }
        }
    }

    let mut live_outs: Vec<(Value, LiveOutKind)> = Vec::new();
    let mut accumulators: Vec<RawAccumulator> = Vec::new();
    let mut acc_by_phi: HashMap<Value, usize> = HashMap::new();
    let mut committed_inst_vals: HashSet<Value> = HashSet::new();
    let mut committed_tri_vals: HashSet<Value> = HashSet::new();

    let back_edge_indices: Vec<usize> = ir.blocks[header]
        .preds
        .iter()
        .enumerate()
        .filter(|&(_, q)| loop_blocks.contains(q))
        .map(|(i, _)| i)
        .collect();
    if back_edge_indices.is_empty() {
        return Err("no back-edge pred in header preds".to_owned());
    }
    let mut back_to_header_phi: HashMap<Value, Value> = HashMap::new();
    for phi in &ir.blocks[header].phis {
        for &bi in &back_edge_indices {
            back_to_header_phi.insert(phi.args[bi], phi.value);
        }
        back_to_header_phi.insert(phi.value, phi.value);
    }

    let is_iter_inst = |v: Value| -> bool {
        let vs = ir.strip_mov(v);
        let Some(&site) = ir.def_inst.get(&vs) else {
            return false;
        };
        let inst = ir.inst(site);
        if inst.name() == "v_cndmask_b32"
            && let Fields::Valu(val) = &inst.fields
            && val.src.len() >= 2
            && const_u32(&val.src[0]) == Some(0)
            && const_u32(&val.src[1]) == Some(u32::MAX)
        {
            return true;
        }
        if inst.name() == "s_add_i32"
            && let Fields::Sop { src, .. } = &inst.fields
            && src.len() >= 2
            && const_u32(&src[1]) == Some(1)
        {
            return true;
        }
        if inst.name() == "v_add_nc_u32"
            && let Fields::Valu(val) = &inst.fields
            && val.src.len() >= 2
            && (const_u32(&val.src[0]) == Some(1) || const_u32(&val.src[1]) == Some(1))
        {
            return true;
        }
        false
    };
    let cb_site_set: HashSet<Site> = tri
        .callback
        .as_ref()
        .map(|cb| raw_callback_sites(ir, cb).into_iter().collect())
        .unwrap_or_default();
    let mut iter_counter_phis: HashSet<Value> = HashSet::new();
    for phi in &ir.blocks[header].phis {
        if back_edge_indices.iter().any(|&bi| is_iter_inst(phi.args[bi])) {
            iter_counter_phis.insert(phi.value);
        }
    }
    for &b in loop_blocks {
        for (i, inst) in ir.blocks[b].insts.iter().enumerate() {
            if cb_site_set.contains(&(b, i)) {
                continue;
            }
            let src_val = match (inst.name(), &inst.fields) {
                ("v_add_nc_u32", Fields::Valu(val)) if val.src.len() >= 2 => {
                    if const_u32(&val.src[0]) == Some(1) {
                        read_op(inst, &val.src[1])
                    } else if const_u32(&val.src[1]) == Some(1) {
                        read_op(inst, &val.src[0])
                    } else {
                        None
                    }
                }
                ("s_add_i32", Fields::Sop { src, .. }) if src.len() >= 2 => {
                    if const_u32(&src[1]) == Some(1) {
                        read_op(inst, &src[0])
                    } else if const_u32(&src[0]) == Some(1) {
                        read_op(inst, &src[1])
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(sv) = src_val
                && let Some(w) = primary_write(inst)
                && let Some(hp) = ir.trace_to_header_phi(sv, header, loop_blocks)
                && find_updated_header_phi(ir, w, header, loop_blocks) == Some(hp)
            {
                iter_counter_phis.insert(hp);
            }
        }
    }

    for v in live_out_vals {
        let header_phi = back_to_header_phi
            .get(&v)
            .copied()
            .or_else(|| find_updated_header_phi(ir, v, header, loop_blocks));

        if is_iter_inst(v) || header_phi.is_some_and(|hp| iter_counter_phis.contains(&hp)) {
            live_outs.push((v, LiveOutKind::IterOverflowZero));
            continue;
        }

        if let Some(hp) = header_phi {
            if tmax_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedRayT));
                continue;
            }
            if tri.hit_tri_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedHitSentinel));
                committed_tri_vals.insert(v);
                continue;
            }
            if tri.hit_inst_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedHitSentinel));
                committed_inst_vals.insert(v);
                continue;
            }
            if tri.hit_u_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedBaryU));
                continue;
            }
            if tri.hit_v_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedBaryV));
                continue;
            }
            if tri.hit_ff_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedFrontFace));
                continue;
            }
            if tri.flags_phi == Some(hp)
                && is_only_implicit_or_disjoint_outside(
                    ir,
                    ex,
                    header,
                    v,
                    loop_blocks,
                    other_skipped,
                    meets,
                )
            {
                continue;
            }
            if let Some(cb) = &tri.callback
                && let Some(next_val) = find_callback_accumulator_next(ir, hp, v, cb, loop_blocks)
            {
                let acc_idx = if let Some(&idx) = acc_by_phi.get(&hp) {
                    accumulators[idx].out_vals.push(v);
                    idx
                } else {
                    let idx = accumulators.len();
                    acc_by_phi.insert(hp, idx);
                    let in_loop_vals: Vec<Value> =
                        expand_forward_in_loop(ir, hp, header, loop_blocks)
                            .into_iter()
                            .collect();
                    accumulators.push(RawAccumulator {
                        header_phi: hp,
                        in_loop_vals,
                        next_val,
                        out_vals: vec![v],
                    });
                    idx
                };
                live_outs.push((v, LiveOutKind::Accumulator(acc_idx)));
                continue;
            }
        }

        if is_only_exec_or_dead_outside(ir, v, loop_blocks) {
            continue;
        }

        let cb_only_blocks: HashSet<usize> = match tri.callback.as_ref().map(|cb| &cb.kind) {
            Some(RawCallbackKind::Blocks { blocks, .. }) => blocks.iter().copied().collect(),
            _ => HashSet::new(),
        };
        if is_pure_bvh_internal_scratch(
            ir,
            v,
            loop_blocks,
            &tri.hit_and_cb_blocks,
            &tri.bvh_tri_setup_sites,
            &cb_only_blocks,
        )
            || is_only_implicit_or_disjoint_outside(
                ir,
                ex,
                header,
                v,
                loop_blocks,
                other_skipped,
                meets,
            )
        {
            continue;
        }

        let def_desc = match ir.def_inst.get(&v) {
            Some(&s) => format!("B{}:{} ({})", s.0, s.1, ir.inst(s).name()),
            None => match ir.def_phi.get(&v) {
                Some(&(b, pi)) => format!("PHI B{b}:{pi} ({:?})", ir.blocks[b].phis[pi].reg),
                None => "unknown".to_owned(),
            },
        };
        return Err(format!("unrecognized live-out value {v:?} ({def_desc})"));
    }

    if let Some(cb) = &tri.callback {
        let cb_sites_set: HashSet<Site> = raw_callback_sites(ir, cb).into_iter().collect();
        for phi in &ir.blocks[header].phis {
            let hp = phi.value;
            if tmax_phi == Some(hp)
                || tri.hit_tri_phi == Some(hp)
                || tri.hit_inst_phi == Some(hp)
                || tri.hit_u_phi == Some(hp)
                || tri.hit_v_phi == Some(hp)
                || tri.hit_ff_phi == Some(hp)
                || tri.flags_phi == Some(hp)
                || acc_by_phi.contains_key(&hp)
                || matches!(phi.reg, Reg::S(_))
            {
                continue;
            }
            let expanded = expand_forward_in_loop(ir, hp, header, loop_blocks);
            let read_in_cb = expanded.iter().any(|ev| {
                ir.inst_uses
                    .get(ev)
                    .is_some_and(|uses| uses.iter().any(|u| cb_sites_set.contains(u)))
            });
            if read_in_cb {
                for &bi in &back_edge_indices {
                    let back_val = phi.args[bi];
                    if let Some(next_val) =
                        find_callback_accumulator_next(ir, hp, back_val, cb, loop_blocks)
                    {
                        let idx = accumulators.len();
                        acc_by_phi.insert(hp, idx);
                        accumulators.push(RawAccumulator {
                            header_phi: hp,
                            in_loop_vals: expanded.into_iter().collect(),
                            next_val,
                            out_vals: Vec::new(),
                        });
                        break;
                    }
                }
            }
        }
    }

    Ok((live_outs, accumulators, committed_inst_vals, committed_tri_vals))
}

fn is_pure_bvh_internal_scratch(
    ir: &SsaProg,
    start: Value,
    loop_blocks: &HashSet<usize>,
    hit_and_cb_blocks: &HashSet<usize>,
    bvh_tri_setup_sites: &HashSet<Site>,
    cb_only_blocks: &HashSet<usize>,
) -> bool {
    let mut visited = HashSet::new();
    let mut work = vec![start];
    let mut saw_bvh_internal_def = false;
    while let Some(v) = work.pop() {
        if !visited.insert(v) {
            continue;
        }
        if let Some(&site) = ir.def_inst.get(&v) {
            if !loop_blocks.contains(&site.0) {
                continue;
            }
            if hit_and_cb_blocks.contains(&site.0) {
                if !bvh_tri_setup_sites.contains(&site) {
                    return false;
                }
                continue;
            }
            saw_bvh_internal_def = true;
        } else if let Some(&(pb, pi)) = ir.def_phi.get(&v) {
            if !loop_blocks.contains(&pb) {
                continue;
            }
            if cb_only_blocks.contains(&pb)
                || (hit_and_cb_blocks.contains(&pb) && bvh_tri_setup_sites.is_empty())
            {
                return false;
            }
            for &arg in &ir.blocks[pb].phis[pi].args {
                if arg.0 != u32::MAX {
                    work.push(arg);
                }
            }
        }
    }
    saw_bvh_internal_def
}

fn is_only_exec_or_dead_outside(ir: &SsaProg, v: Value, loop_blocks: &HashSet<usize>) -> bool {
    if let Some(uses) = ir.inst_uses.get(&v) {
        for &(b, i) in uses {
            if loop_blocks.contains(&b) {
                continue;
            }
            let inst = ir.inst((b, i));
            let is_exec_restore = matches!(inst.name(), "s_mov_b32" | "s_mov_b64")
                && inst
                    .writes
                    .iter()
                    .all(|&(r, _)| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1));
            if !is_exec_restore {
                return false;
            }
        }
    }
    if let Some(puses) = ir.phi_uses.get(&v) {
        for &(b, pi) in puses {
            if loop_blocks.contains(&b) {
                continue;
            }
            let phi = &ir.blocks[b].phis[pi];
            if ir.inst_uses.contains_key(&phi.value) || ir.phi_uses.contains_key(&phi.value) {
                return false;
            }
        }
    }
    true
}

fn find_callback_accumulator_next(
    ir: &SsaProg,
    hp: Value,
    out_v: Value,
    cb: &RawCallback,
    loop_blocks: &HashSet<usize>,
) -> Option<Value> {
    let cb_sites: HashSet<Site> = raw_callback_sites(ir, cb).into_iter().collect();
    let cb_blocks: HashSet<usize> = match &cb.kind {
        RawCallbackKind::Blocks { blocks, .. } => blocks.iter().copied().collect(),
        RawCallbackKind::Inline { block, .. } => HashSet::from([*block]),
    };

    let mut visited = HashSet::new();
    let mut work = vec![out_v];
    let mut found = None;
    while let Some(v) = work.pop() {
        if !visited.insert(v) || v == hp {
            continue;
        }
        if let Some(&site) = ir.def_inst.get(&v) {
            if cb_sites.contains(&site) {
                found = Some(v);
                break;
            }
            if loop_blocks.contains(&site.0)
                && ir.inst(site).name() == "v_mov_b32"
                && let Fields::Valu(val) = &ir.inst(site).fields
                && val.src.len() == 1
                && let Some(src) = read_op(ir.inst(site), &val.src[0])
            {
                work.push(src);
            }
        } else if let Some(&(pb, pi)) = ir.def_phi.get(&v) {
            if cb_blocks.contains(&pb) && !matches!(cb.kind, RawCallbackKind::Inline { .. }) {
                found = Some(v);
                break;
            }
            if loop_blocks.contains(&pb) {
                for &arg in &ir.blocks[pb].phis[pi].args {
                    if arg != hp && arg.0 != u32::MAX {
                        work.push(arg);
                    }
                }
            }
        }
    }
    found
}

fn is_only_implicit_or_disjoint_outside(
    ir: &SsaProg,
    ex: &ExecInfo,
    header: usize,
    start: Value,
    loop_blocks: &HashSet<usize>,
    other_skipped: &HashSet<usize>,
    meets: &mut Meets,
) -> bool {
    let mut tainted = HashSet::new();
    let mut tainted_phis: Vec<(usize, usize, Value)> = Vec::new();
    let mut work = vec![start];
    tainted.insert(start);
    while let Some(v) = work.pop() {
        if let Some(ps) = ir.phi_uses.get(&v) {
            for &(pb, pi) in ps {
                if loop_blocks.contains(&pb) || other_skipped.contains(&pb) {
                    continue;
                }
                let pv = ir.blocks[pb].phis[pi].value;
                if tainted.insert(pv) {
                    tainted_phis.push((pb, pi, pv));
                    work.push(pv);
                }
            }
        }
    }

    let mut explicit_uses: Vec<(Value, Site)> = Vec::new();
    for &v in &tainted {
        if let Some(us) = ir.inst_uses.get(&v) {
            for &u in us {
                if loop_blocks.contains(&u.0) || other_skipped.contains(&u.0) {
                    continue;
                }
                explicit_uses.push((v, u));
            }
        }
    }
    if explicit_uses.is_empty() {
        return true;
    }

    tainted_phis.sort_by_key(|&(pb, pi, _)| (ir.rpo[pb], pi));
    let header_reach = {
        let mut entry_exec: Option<Bool> = None;
        for &p in &ir.blocks[header].preds {
            if loop_blocks.contains(&p) || ir.rpo[p] == usize::MAX {
                continue;
            }
            let pe = ex.out_exec[p];
            match entry_exec {
                None => entry_exec = Some(pe),
                Some(prev) if prev == pe => {}
                Some(_) => {
                    entry_exec = Some(Bool::TRUE);
                    break;
                }
            }
        }
        entry_exec.unwrap_or(ex.reach[header])
    };
    let mut valid_phi_conds: HashMap<Value, Vec<(Atom, Bool, bool)>> = HashMap::new();
    let mut has_header_reach: HashMap<Value, bool> = HashMap::new();
    valid_phi_conds.insert(start, Vec::new());
    has_header_reach.insert(start, header_reach != Bool::TRUE);

    for &(pb, pi, pv) in &tainted_phis {
        let blk = &ir.blocks[pb];
        if ir.rpo[pb] == usize::MAX || blk.preds.iter().any(|&q| ir.rpo[q] >= ir.rpo[pb]) {
            valid_phi_conds.insert(pv, Vec::new());
            has_header_reach.insert(pv, false);
            continue;
        }
        let phi = &blk.phis[pi];
        let mut tainted_edges: Vec<(usize, Value)> = Vec::new();
        for (edge_idx, &arg) in phi.args.iter().enumerate() {
            if tainted.contains(&arg) {
                tainted_edges.push((edge_idx, arg));
            }
        }
        if tainted_edges.is_empty() {
            valid_phi_conds.insert(pv, Vec::new());
            has_header_reach.insert(pv, false);
            continue;
        }
        let hr = tainted_edges
            .iter()
            .all(|&(_, arg)| has_header_reach.get(&arg).copied().unwrap_or(false));
        has_header_reach.insert(pv, hr);

        let mut conds: Vec<(Atom, Bool, bool)> = valid_phi_conds
            .get(&tainted_edges[0].1)
            .cloned()
            .unwrap_or_default();
        for &(_, arg) in &tainted_edges[1..] {
            let other = valid_phi_conds.get(&arg);
            conds.retain(|c| other.is_some_and(|o| o.contains(c)));
        }

        for mphi in &blk.phis {
            let Some(edge_masks) = ex.phi_masks.get(&mphi.value) else {
                continue;
            };
            let Some(&mb) = ex.masks.get(&mphi.value) else {
                continue;
            };
            let atom = Atom::Phi(mphi.value);
            if ex.bdd.node(mb) != Some((atom, Bool::FALSE, Bool::TRUE)) {
                continue;
            }
            let expected = match edge_masks.get(tainted_edges[0].0).copied() {
                Some(Bool::TRUE) => true,
                Some(Bool::FALSE) => false,
                _ => continue,
            };
            let want = if expected { Bool::TRUE } else { Bool::FALSE };
            if tainted_edges
                .iter()
                .all(|&(ei, _)| edge_masks.get(ei).copied() == Some(want))
            {
                let item = (atom, mb, expected);
                if !conds.contains(&item) {
                    conds.push(item);
                }
            }
        }

        valid_phi_conds.insert(pv, conds);
    }

    for (v, u) in explicit_uses {
        let load_cond = ex.make_load_cond(u);
        if load_cond.is_empty() {
            return false;
        }
        let phi_conds = valid_phi_conds.get(&v).map(Vec::as_slice).unwrap_or(&[]);
        if !phi_conds.is_empty() {
            let mut fixed: HashMap<Atom, bool> = HashMap::with_capacity(phi_conds.len());
            let mut contradiction = false;
            for &(atom, _, expected) in phi_conds {
                if let Some(&prev) = fixed.get(&atom)
                    && prev != expected
                {
                    contradiction = true;
                    break;
                }
                fixed.insert(atom, expected);
            }
            if contradiction
                || load_cond
                    .iter()
                    .any(|&(b, want)| !ex.bdd.sat_under_atoms(b, want, &fixed))
            {
                continue;
            }
        }
        if has_header_reach.get(&v).copied().unwrap_or(false) {
            let mut cond = load_cond;
            for &(_, mb, expected) in phi_conds {
                cond.push((mb, expected));
            }
            cond.push((header_reach, true));
            if !ex.bdd.sat_cached(&cond, meets) {
                continue;
            }
        }
        return false;
    }
    true
}
