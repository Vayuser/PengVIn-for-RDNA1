use crate::gfx10::{Fields, Instruction, Operand};

use super::cfg::{Cfg, Terminator, collect_sgpr_rw};

pub(crate) const UNKNOWN: u8 = 0;
pub(crate) const LIVE: u8 = 1;
pub(crate) const ALL: u8 = 2;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ExecState {
    pub exec: u8,
    sgpr: [u8; 128],
    nonempty_masks: u128,
    single_masks: u128,
}

impl ExecState {
    const EXEC: u128 = 1 << 126;

    pub(crate) fn exec_nonempty(&self) -> bool {
        self.nonempty_masks & Self::EXEC != 0
    }

    pub(crate) fn exec_at_most_one(&self) -> bool {
        self.single_masks & Self::EXEC != 0
    }

    fn meet(&mut self, other: &Self) -> bool {
        let mut changed = self.nonempty_masks & !other.nonempty_masks != 0;
        self.nonempty_masks &= other.nonempty_masks;
        changed |= self.single_masks & !other.single_masks != 0;
        self.single_masks &= other.single_masks;
        let mut join = |a: &mut u8, b: u8| {
            let v = if *a == b { b } else { UNKNOWN };
            if v != *a {
                *a = v;
                changed = true;
            }
        };
        join(&mut self.exec, other.exec);
        for (a, &b) in self.sgpr.iter_mut().zip(&other.sgpr) {
            join(a, b);
        }
        changed
    }

    fn value(&self, op: &Operand, lanes: u8) -> u8 {
        match *op {
            Operand::Scalar { code: 126, .. } => self.exec,
            Operand::Scalar { code, .. } if usize::from(code) + usize::from(lanes) <= 106 => {
                let v = self.sgpr[usize::from(code)];
                if (1..lanes).all(|k| self.sgpr[usize::from(code + k)] == v) {
                    v
                } else {
                    UNKNOWN
                }
            }
            _ => UNKNOWN,
        }
    }

    pub(crate) fn step(&mut self, inst: &Instruction, wave64: bool, pixel: bool) {
        let name = inst.name().unwrap_or("");
        let fields = inst.fields(wave64);
        let lanes = if wave64 { 2u8 } else { 1 };
        let mut read = [false; 128];
        let mut written = [false; 128];
        collect_sgpr_rw(&fields, name, &mut read, &mut written);
        let exec_written = written[126]
            || (wave64 && written[127])
            || name.starts_with("v_cmpx_")
            || name.contains("saveexec")
            || name.contains("wrexec");
        let suffix = if wave64 { "_b64" } else { "_b32" };
        let base = name.strip_suffix(suffix);
        let mut new_exec = UNKNOWN;
        let mut new_dst: Option<(u8, u8)> = None;
        let mut nonempty = 0;
        let mut single = 0;
        if name.starts_with("s_movrel") || name.starts_with("s_set_gpr_idx") {
            self.nonempty_masks = 0;
            self.single_masks = 0;
        }
        if let Fields::Sop {
            dst: Some(Operand::Scalar { code: dst, .. }),
            src,
            ..
        } = &fields
        {
            let dst = *dst;
            if wave64 {
                let one = |o: &Operand| matches!(o, Operand::Scalar { code: c @ 0..=104, dwords: 2 }
                    if self.single_masks & (1u128 << *c) != 0);
                match base {
                    Some("s_lshl") if dst <= 104 && matches!(src.first(), Some(Operand::Const(129) | Operand::Literal(1))) => {
                        single = 1u128 << dst;
                    }
                    Some("s_and_saveexec") if dst <= 104 && src.first().is_some_and(one) => single = Self::EXEC,
                    Some("s_and") if dst == 126 && src.iter().any(one) => single = Self::EXEC,
                    _ => {}
                }
            }
            let copies_mask = match (base, src.first()) {
                (Some("s_mov"), Some(Operand::Scalar { code, dwords })) => {
                    (dst == 126 || dst + lanes <= 106)
                        && *dwords == lanes
                        && self.nonempty_masks & (1u128 << *code) != 0
                }
                (Some(op), _) if op.ends_with("_saveexec") => dst + lanes <= 106 && self.exec_nonempty(),
                _ => false,
            };
            if copies_mask {
                nonempty = 1u128 << dst;
            }
            let v = |i: usize| src.get(i).map_or(UNKNOWN, |o| self.value(o, lanes));
            let result = match base {
                Some("s_mov") => Some(v(0)),
                Some("s_wqm") => Some(match v(0) {
                    ALL => ALL,
                    LIVE if pixel => ALL,
                    LIVE => LIVE,
                    _ => UNKNOWN,
                }),
                Some("s_or") => Some(match (v(0), v(1)) {
                    (ALL, _) | (_, ALL) => ALL,
                    (LIVE, LIVE) => LIVE,
                    _ => UNKNOWN,
                }),
                Some("s_and") => Some(match (v(0), v(1)) {
                    (ALL, x) | (x, ALL) => x,
                    (LIVE, LIVE) => LIVE,
                    _ => UNKNOWN,
                }),
                Some("s_and_saveexec") => {
                    new_exec = match (self.exec, v(0)) {
                        (ALL, x) | (x, ALL) => x,
                        (LIVE, LIVE) => LIVE,
                        _ => UNKNOWN,
                    };
                    Some(self.exec)
                }
                Some("s_or_saveexec") => {
                    new_exec = match (self.exec, v(0)) {
                        (ALL, _) | (_, ALL) => ALL,
                        (LIVE, LIVE) => LIVE,
                        _ => UNKNOWN,
                    };
                    Some(self.exec)
                }
                _ => None,
            };
            if let Some(r) = result {
                if dst == 126 {
                    new_exec = r;
                } else if !name.contains("saveexec") || dst != 126 {
                    new_dst = Some((dst, r));
                }
            }
        }
        for c in 0..106 {
            if written[c] {
                self.sgpr[c] = UNKNOWN;
                let word = 1u128 << c;
                let killed = word | if wave64 { word >> 1 } else { 0 };
                self.nonempty_masks &= !killed;
                self.single_masks &= !killed;
            }
        }
        if let Some((dst, r)) = new_dst
            && usize::from(dst) + usize::from(lanes) <= 106
        {
            for k in 0..lanes {
                self.sgpr[usize::from(dst + k)] = r;
            }
        }
        if exec_written {
            self.exec = new_exec;
            self.nonempty_masks &= !Self::EXEC;
            self.single_masks &= !Self::EXEC;
        }
        self.nonempty_masks |= nonempty;
        self.single_masks |= single;
    }
}

fn nonempty_successor(block: &super::cfg::BasicBlock, wave64: bool) -> Option<usize> {
    let Terminator::Branch { cond_op, taken, not_taken } = block.term else {
        return None;
    };
    if taken == not_taken {
        return None;
    }
    match cond_op {
        "s_cbranch_execz" => Some(not_taken),
        "s_cbranch_execnz" => Some(taken),
        "s_cbranch_scc0" | "s_cbranch_scc1" => {
            let name = block.insts.last()?.name()?;
            let op = name.strip_suffix(if wave64 { "_b64" } else { "_b32" })?;
            (op.ends_with("_wrexec") || op.ends_with("_saveexec"))
                .then_some(if cond_op == "s_cbranch_scc1" { taken } else { not_taken })
        }
        _ => None,
    }
}

fn rq_sgpr_write_mask(rq: &super::rayquery::Plan, block_id: usize, wave64: bool) -> u128 {
    let mut written = [false; 128];
    rq.collect_block_sgpr_writes(block_id, wave64, &mut written);
    (0..106)
        .filter(|&c| written[c])
        .fold(0u128, |bits, c| bits | 1u128 << c)
}

pub(crate) fn analyze(
    cfg: &Cfg,
    wave64: bool,
    pixel: bool,
    counted: bool,
    rq: &super::rayquery::Plan,
) -> Vec<ExecState> {
    analyze_with_masks(cfg, wave64, pixel, counted, rq, false)
}

pub(crate) fn analyze_with_masks(
    cfg: &Cfg,
    wave64: bool,
    pixel: bool,
    counted: bool,
    rq: &super::rayquery::Plan,
    track_masks: bool,
) -> Vec<ExecState> {
    let n = cfg.blocks.len();
    let rq_sgpr_written: Vec<u128> = if rq.is_active() {
        (0..n).map(|bi| rq_sgpr_write_mask(rq, bi, wave64)).collect()
    } else {
        Vec::new()
    };
    let track_masks = track_masks && !rq.is_active() && !cfg.blocks.iter().any(|block| {
        matches!(block.term, Terminator::Call { .. } | Terminator::IndirectJump { .. })
    });
    let entry = ExecState {
        exec: if pixel || counted { LIVE } else { ALL },
        sgpr: [UNKNOWN; 128],
        single_masks: 0,
        nonempty_masks: if track_masks && !counted { ExecState::EXEC } else { 0 },
    };
    let mut ins: Vec<Option<ExecState>> = vec![None; n];
    ins[0] = Some(entry);
    let mut work: Vec<usize> = vec![0];
    while let Some(b) = work.pop() {
        let Some(mut st) = ins[b].clone() else {
            continue;
        };
        if let Some(&mask) = rq_sgpr_written.get(b) {
            let mut rem = mask;
            while rem != 0 {
                let c = rem.trailing_zeros() as usize;
                st.sgpr[c] = UNKNOWN;
                rem &= rem - 1;
            }
        }
        for inst in &cfg.blocks[b].insts {
            st.step(inst, wave64, pixel);
        }
        let nonempty = if track_masks { nonempty_successor(&cfg.blocks[b], wave64) } else { None };
        if !track_masks {
            st.single_masks = 0;
        }
        let masks = st.nonempty_masks;
        for s in cfg.successors(b) {
            st.nonempty_masks = if nonempty == Some(s) { masks | ExecState::EXEC } else { masks };
            let changed = match &mut ins[s] {
                Some(cur) => cur.meet(&st),
                slot @ None => {
                    *slot = Some(st.clone());
                    true
                }
            };
            if changed {
                work.push(s);
            }
        }
    }
    ins.into_iter()
        .map(|s| {
            s.unwrap_or(ExecState {
                exec: UNKNOWN,
                sgpr: [UNKNOWN; 128],
                single_masks: 0,
                nonempty_masks: 0,
            })
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Lane,
    Scalar,
    Breaker,
}

fn implicit_lod(name: &str) -> bool {
    let rest = name.strip_prefix("image_sample").or_else(|| name.strip_prefix("image_gather4"));
    name == "image_get_lod" || rest.is_some_and(|rest| !rest.split('_').any(|t| matches!(t, "l" | "lz" | "d" | "cd")))
}

fn reads_the_quad(fields: &Fields, name: &str) -> bool {
    let shared = |o: &Operand| !matches!(o, Operand::Vector { .. });
    implicit_lod(name) && matches!(fields, Fields::Image { rsrc, sampler, .. } if shared(rsrc) && sampler.as_ref().is_none_or(shared))
}

pub(crate) fn derives_from_quads(cfg: &Cfg) -> bool {
    cfg.blocks.iter().flat_map(|b| &b.insts).any(|inst| {
        inst.encoding == crate::gfx10::Encoding::Mimg
            && inst.name().is_some_and(|name| !name.starts_with("image_gather4") && implicit_lod(name))
    })
}

fn class_of(inst: &Instruction, fields: &Fields, name: &str, quads: bool) -> Class {
    use crate::gfx10::Encoding as E;
    let mut read = [false; 128];
    let mut written = [false; 128];
    collect_sgpr_rw(fields, name, &mut read, &mut written);
    if matches!(name, "s_round_mode" | "s_setreg_imm32_b32") {
        return Class::Breaker;
    }
    if written[126]
        || written[127]
        || name.starts_with("v_cmpx_")
        || name.contains("saveexec")
        || name.contains("wrexec")
        || (quads && inst.encoding == E::Mimg && reads_the_quad(fields, name))
    {
        return Class::Breaker;
    }
    match inst.encoding {
        E::Sop1 | E::Sop2 | E::Sopc | E::Sopk => {
            if name.starts_with("s_movrel") || name.starts_with("s_set_gpr_idx") {
                Class::Breaker
            } else {
                Class::Scalar
            }
        }
        E::Sopp => {
            if name == "s_barrier" || name.starts_with("s_sendmsg") || name.starts_with("s_ttrace") {
                Class::Breaker
            } else {
                Class::Scalar
            }
        }
        E::Smem => {
            if name.contains("_store") || name.contains("_atomic") || name.starts_with("s_dcache") || name == "s_gl1_inv" {
                Class::Breaker
            } else {
                Class::Scalar
            }
        }
        E::Exp => Class::Breaker,
        E::Ds => {
            if name.starts_with("ds_gws") {
                Class::Breaker
            } else if matches!(name, "ds_swizzle_b32" | "ds_permute_b32" | "ds_bpermute_b32") {
                Class::Scalar
            } else {
                Class::Lane
            }
        }
        E::Vop1 | E::Vop2 | E::Vopc | E::Vop3 | E::Vop3p => {
            let Fields::Valu(v) = fields else {
                return Class::Breaker;
            };
            let cross = v.dpp.is_some()
                || matches!(
                    name,
                    "v_readlane_b32" | "v_readfirstlane_b32" | "v_writelane_b32" | "v_permlane16_b32" | "v_permlanex16_b32"
                );
            let scalar_dst = written.iter().take(126).any(|&w| w);
            let ballot = name.starts_with("v_cmp_")
                || name.contains("_co_")
                || name.starts_with("v_div_scale")
                || name.starts_with("v_mad_u64_u32")
                || name.starts_with("v_mad_i64_i32");
            if cross || (scalar_dst && !ballot) {
                Class::Scalar
            } else {
                Class::Lane
            }
        }
        _ => Class::Lane,
    }
}

pub(crate) fn empty_on_zero(insts: &[Instruction], wave64: bool, quads: bool) -> bool {
    insts.iter().all(|inst| {
        let name = inst.name().unwrap_or("");
        if matches!(name, "s_clause" | "s_waitcnt" | "s_nop") {
            return true;
        }
        let fields = inst.fields(wave64);
        if class_of(inst, &fields, name, quads) != Class::Lane {
            return false;
        }
        match fields {
            Fields::Valu(v) => {
                matches!(v.dst, Some(Operand::Vector { .. }))
                    && v.carry.is_none()
                    && !name.contains("_co_")
                    && !name.starts_with("v_div_scale_")
                    && !name.starts_with("v_mad_i64_")
                    && !name.starts_with("v_mad_u64_")
            }
            Fields::Flat { .. } | Fields::Buffer { .. } | Fields::Image { .. } => true,
            _ => false,
        }
    })
}

fn vgpr_rw(fields: &Fields, name: &str, read: &mut [bool; 256], write: &mut [bool; 256]) {
    if name.starts_with("v_movrel") || name.starts_with("v_swaprel") {
        read.fill(true);
        write.fill(true);
        return;
    }
    let mut mark = |o: &Operand, w: bool| {
        if let Operand::Vector { reg, dwords } = *o {
            for k in 0..dwords.max(1) {
                let r = usize::from(reg) + usize::from(k);
                if r < 256 {
                    read[r] = true;
                    if w {
                        write[r] = true;
                    }
                }
            }
        }
    };
    match fields {
        Fields::Valu(v) => {
            for s in &v.src {
                mark(s, name == "v_swap_b32");
            }
            if let Some(d) = &v.dst {
                mark(d, true);
            }
        }
        Fields::Vintrp { dst, src, .. } => {
            mark(src, false);
            mark(dst, true);
        }
        Fields::Ds { dst, addr, data, .. } => {
            if let Some(a) = addr {
                mark(a, false);
            }
            for d in data {
                mark(d, false);
            }
            if let Some(d) = dst {
                mark(d, true);
            }
        }
        Fields::Buffer { data, addr, .. } => {
            mark(addr, false);
            if let Some(d) = data {
                mark(d, true);
            }
        }
        Fields::Image { data, addr, .. } => {
            for a in addr {
                mark(a, false);
            }
            mark(data, true);
        }
        Fields::Flat { dst, addr, data, .. } => {
            if let Some(a) = addr {
                mark(a, false);
            }
            if let Some(d) = data {
                mark(d, false);
            }
            if let Some(d) = dst {
                mark(d, true);
            }
        }
        Fields::Exp { src, .. } => {
            for s in src.iter().flatten() {
                mark(s, false);
            }
        }
        Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } => {}
    }
}

fn reads_scc_like(fields: &Fields) -> bool {
    let Fields::Valu(v) = fields else {
        return false;
    };
    v.src.iter().any(|o| matches!(o, Operand::Const(251..=254)))
}

fn writes_memory(inst: &Instruction, name: &str) -> bool {
    use crate::gfx10::Encoding as E;
    matches!(inst.encoding, E::Mubuf | E::Mtbuf | E::Mimg | E::Flat | E::Global | E::Scratch)
        && (name.contains("store") || name.contains("atomic"))
}

pub(crate) fn is_strict_exec_shrink(fields: &Fields, name: &str) -> bool {
    if name.starts_with("v_cmpx_") || name.starts_with("s_and_saveexec_") {
        return true;
    }
    if let Fields::Sop {
        dst: Some(Operand::Scalar { code: 126, .. }),
        src,
        ..
    } = fields
    {
        if name.starts_with("s_and_b") {
            return src
                .iter()
                .any(|o| matches!(o, Operand::Scalar { code: 126, .. }));
        }
        if name.starts_with("s_andn2_b") {
            return matches!(src.first(), Some(Operand::Scalar { code: 126, .. }));
        }
    }
    false
}

pub(crate) fn is_cross_lane_vgpr_read(
    inst: &Instruction,
    fields: &Fields,
    name: &str,
    pixel: bool,
) -> bool {
    use crate::gfx10::Encoding as E;
    if pixel && inst.encoding == E::Mimg && reads_the_quad(fields, name) {
        return true;
    }
    if matches!(
        name,
        "v_readlane_b32"
            | "v_readfirstlane_b32"
            | "v_writelane_b32"
            | "v_permlane16_b32"
            | "v_permlanex16_b32"
            | "ds_swizzle_b32"
            | "ds_permute_b32"
            | "ds_bpermute_b32"
    ) {
        return true;
    }
    if let Fields::Valu(v) = fields
        && v.dpp.is_some()
    {
        return true;
    }
    false
}

pub(crate) struct RegionPlan {
    pub end: usize,
    pub hoisted: Vec<usize>,
    pub region: Vec<usize>,
}

pub(crate) fn lane_mask_bit_src(fields: &Fields, name: &str) -> Option<u8> {
    let Fields::Valu(v) = fields else {
        return None;
    };
    if matches!(
        name,
        "v_cndmask_b32" | "v_add_co_ci_u32" | "v_sub_co_ci_u32" | "v_subrev_co_ci_u32"
    ) {
        if let Some(&Operand::Scalar { code, .. }) = v.src.get(2) {
            return Some(code & 0x7F);
        }
    } else if name.starts_with("v_div_fmas_") {
        return Some(106);
    }
    None
}

fn is_lds_region_breaker(inst: &Instruction, fields: &Fields, name: &str) -> bool {
    match (&inst.encoding, fields) {
        (crate::gfx10::Encoding::Ds, _) => !matches!(
            name,
            "ds_swizzle_b32" | "ds_permute_b32" | "ds_bpermute_b32" | "ds_nop"
        ),
        (_, Fields::Buffer { lds: true, .. }) | (_, Fields::Flat { lds: true, .. }) => true,
        _ => false,
    }
}

pub(crate) fn plan_region(
    insts: &[Instruction],
    start: usize,
    wave64: bool,
    quads: bool,
    break_on_lds: bool,
    break_on_scalar_vcmp: bool,
    defer_region_ballots: bool,
) -> Option<RegionPlan> {
    let mut r_read = [false; 128];
    let mut r_write = [false; 128];
    let mut r_mask_pair: [Option<(u8, u8)>; 128] = [None; 128];
    let mut r_scc = false;
    let mut r_stores = false;
    let mut rv_read = [false; 256];
    let mut rv_write = [false; 256];
    let mut region: Vec<usize> = Vec::new();
    let mut hoisted: Vec<usize> = Vec::new();
    for (j, inst) in insts.iter().enumerate().skip(start) {
        let name = inst.name().unwrap_or("");
        let fields = inst.fields(wave64);
        match class_of(inst, &fields, name, quads) {
            Class::Breaker => break,
            Class::Lane => {
                if (break_on_lds && is_lds_region_breaker(inst, &fields, name))
                    || (break_on_scalar_vcmp
                        && (super::wave64::is_scalar_uniform_vcmp(&fields, name)
                            || matches!(name, "ds_append" | "ds_consume")))
                {
                    break;
                }
                if defer_region_ballots {
                    let mut iread = [false; 128];
                    let mut iwrite = [false; 128];
                    super::cfg::collect_sgpr_rw_with_implicit(
                        &fields,
                        name,
                        wave64,
                        &mut iread,
                        &mut iwrite,
                    );
                    let mut non_mask_read = iread;
                    if let Some(mask_base) = lane_mask_bit_src(&fields, name)
                        && r_mask_pair[usize::from(mask_base)] == Some((mask_base, 0))
                        && (!wave64
                            || (usize::from(mask_base) + 1 < 128
                                && r_mask_pair[usize::from(mask_base) + 1]
                                    == Some((mask_base, 1))))
                    {
                        let mask_lo = usize::from(mask_base);
                        let mask_hi = usize::from(mask_base.saturating_add(1));
                        non_mask_read[mask_lo] = false;
                        if wave64 && mask_hi < 128 {
                            non_mask_read[mask_hi] = false;
                        }
                        if let Fields::Valu(v) = &fields {
                            let data_srcs = if name.starts_with("v_div_fmas_") {
                                v.src.as_slice()
                            } else {
                                &v.src[..v.src.len().min(2)]
                            };
                            for s in data_srcs {
                                match *s {
                                    Operand::Scalar { code, dwords } => {
                                        for k in 0..dwords.max(1) {
                                            let c = usize::from(code.saturating_add(k));
                                            if c < 128 {
                                                non_mask_read[c] = true;
                                            }
                                        }
                                    }
                                    Operand::Const(251) => {
                                        non_mask_read[106] = true;
                                        if wave64 {
                                            non_mask_read[107] = true;
                                        }
                                    }
                                    Operand::Const(252) => {
                                        non_mask_read[126] = true;
                                        if wave64 {
                                            non_mask_read[127] = true;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    if (0..128).any(|c| non_mask_read[c] && r_write[c]) {
                        break;
                    }
                    for c in 0..128 {
                        r_read[c] |= iread[c];
                        if iwrite[c] {
                            r_write[c] = true;
                            r_mask_pair[c] = None;
                        }
                    }
                    if let Some(base) = super::wave64::non_exec_ballot_dst(&fields, name) {
                        let b = usize::from(base);
                        if b < 128 {
                            r_mask_pair[b] = Some((base, 0));
                            if wave64 && b + 1 < 128 {
                                r_mask_pair[b + 1] = Some((base, 1));
                            }
                        }
                    }
                } else {
                    super::cfg::collect_sgpr_rw_with_implicit(
                        &fields,
                        name,
                        wave64,
                        &mut r_read,
                        &mut r_write,
                    );
                }
                vgpr_rw(&fields, name, &mut rv_read, &mut rv_write);
                r_scc |= reads_scc_like(&fields);
                r_stores |= writes_memory(inst, name);
                region.push(j);
            }
            Class::Scalar => {
                if region.is_empty() {
                    break;
                }
                let mut read = [false; 128];
                let mut written = [false; 128];
                super::cfg::collect_sgpr_rw_with_implicit(
                    &fields,
                    name,
                    wave64,
                    &mut read,
                    &mut written,
                );
                let clash = (0..128).any(|c| (written[c] && (r_read[c] || r_write[c])) || (read[c] && r_write[c]));
                let mut vread = [false; 256];
                let mut vwrite = [false; 256];
                vgpr_rw(&fields, name, &mut vread, &mut vwrite);
                let vclash = (0..256).any(|r| (vwrite[r] && (rv_read[r] || rv_write[r])) || (vread[r] && rv_write[r]));
                let m0 = written[124];
                let smem_after_store = inst.encoding == crate::gfx10::Encoding::Smem && r_stores;
                let scc = r_scc && inst.encoding != crate::gfx10::Encoding::Sopp;
                if clash || vclash || m0 || smem_after_store || scc {
                    break;
                }
                hoisted.push(j);
            }
        }
    }
    let last = *region.last()?;
    hoisted.retain(|&h| h < last);
    Some(RegionPlan {
        end: last + 1,
        hoisted,
        region,
    })
}

fn constant_operand(op: &Operand, known: &[bool; 128]) -> bool {
    match *op {
        Operand::Const(c) => c < 251,
        Operand::Literal(_) => true,
        Operand::Scalar { code, dwords } => (0..dwords.max(1)).all(|k| {
            let c = usize::from(code) + usize::from(k);
            c < 106 && known[c]
        }),
        _ => false,
    }
}

fn pure_scalar_alu(name: &str) -> bool {
    const PREFIXES: [&str; 30] = [
        "s_mov_", "s_movk_", "s_bfm_", "s_and_b", "s_or_b", "s_xor_b", "s_andn2_b", "s_orn2_b",
        "s_andn1_b", "s_orn1_b", "s_nand_b", "s_nor_b", "s_xnor_b", "s_not_b", "s_lshl_b",
        "s_lshl1_", "s_lshl2_", "s_lshl3_", "s_lshl4_", "s_lshr_b", "s_ashr_i", "s_bfe_",
        "s_add_u32", "s_sub_u32", "s_add_i32", "s_sub_i32", "s_mul_i32", "s_pack_", "s_brev_",
        "s_sext_",
    ];
    PREFIXES.iter().any(|p| name.starts_with(p))
        || matches!(name, "s_min_u32" | "s_min_i32" | "s_max_u32" | "s_max_i32" | "s_abs_i32")
}

fn step_constants(known: &mut [bool; 128], inst: &Instruction, wave64: bool) {
    let name = inst.name().unwrap_or("");
    let fields = inst.fields(wave64);
    let mut read = [false; 128];
    let mut written = [false; 128];
    collect_sgpr_rw(&fields, name, &mut read, &mut written);
    let result = match &fields {
        Fields::Sop { dst: Some(Operand::Scalar { .. }), src, .. }
            if pure_scalar_alu(name) && !name.contains("exec") =>
        {
            let mut ok = src.iter().all(|o| constant_operand(o, known));
            if inst.encoding == crate::gfx10::Encoding::Sopk && name != "s_movk_i32" {
                ok &= (0..128).all(|c| !read[c] || (c < 106 && known[c]));
            }
            ok
        }
        _ => false,
    };
    for c in 0..106 {
        if written[c] {
            known[c] = result;
        }
    }
}

pub(crate) fn literal_samplers(cfg: &Cfg, wave64: bool) -> std::collections::HashSet<usize> {
    let n = cfg.blocks.len();
    let mut ins: Vec<Option<[bool; 128]>> = vec![None; n];
    ins[0] = Some([false; 128]);
    let mut work = vec![0usize];
    while let Some(b) = work.pop() {
        let Some(mut st) = ins[b] else {
            continue;
        };
        for inst in &cfg.blocks[b].insts {
            step_constants(&mut st, inst, wave64);
        }
        for s in cfg.successors(b) {
            let changed = match &mut ins[s] {
                Some(cur) => {
                    let mut ch = false;
                    for (a, &x) in cur.iter_mut().zip(&st) {
                        if *a && !x {
                            *a = false;
                            ch = true;
                        }
                    }
                    ch
                }
                slot @ None => {
                    *slot = Some(st);
                    true
                }
            };
            if changed {
                work.push(s);
            }
        }
    }
    let mut out = std::collections::HashSet::new();
    for (b, blk) in cfg.blocks.iter().enumerate() {
        let Some(mut st) = ins[b] else {
            continue;
        };
        for inst in &blk.insts {
            if let Fields::Image {
                sampler: Some(op @ Operand::Scalar { .. }),
                ..
            } = inst.fields(wave64)
                && constant_operand(&op, &st)
            {
                out.insert(inst.offset);
            }
            step_constants(&mut st, inst, wave64);
        }
    }
    out
}

fn eval_const_u32(op: &Operand, vals: &[Option<u32>; 128]) -> Option<u32> {
    match *op {
        Operand::Const(c) => super::lower::inline_const(c),
        Operand::Literal(x) => Some(x),
        Operand::Scalar { code, .. } if (code as usize) < 106 => vals[code as usize],
        _ => None,
    }
}

fn eval_const_u64(op: &Operand, vals: &[Option<u32>; 128]) -> Option<u64> {
    match *op {
        Operand::Const(c) => {
            let v = super::lower::inline_const(c)?;
            Some(if (193..=208).contains(&c) { v as i32 as i64 as u64 } else { u64::from(v) })
        }
        Operand::Literal(x) => Some(u64::from(x)),
        Operand::Scalar { code, .. } if (code as usize) + 1 < 106 => {
            let lo = vals[code as usize]?;
            let hi = vals[code as usize + 1]?;
            Some(u64::from(lo) | (u64::from(hi) << 32))
        }
        _ => None,
    }
}

fn step_const_vals(vals: &mut [Option<u32>; 128], inst: &Instruction, wave64: bool) {
    let name = inst.name().unwrap_or("");
    let fields = inst.fields(wave64);
    let mut read = [false; 128];
    let mut written = [false; 128];
    collect_sgpr_rw(&fields, name, &mut read, &mut written);

    let mut out_pair: Option<(usize, u32, Option<u32>)> = None;
    if let Fields::Sop {
        dst: Some(Operand::Scalar { code, .. }),
        src,
        imm,
    } = &fields
        && (*code as usize) < 106
        && pure_scalar_alu(name)
        && !name.contains("exec")
    {
        let c = *code as usize;
        let s0 = || src.first().and_then(|o| eval_const_u32(o, vals));
        let s1 = || src.get(1).and_then(|o| eval_const_u32(o, vals));
        let simm = imm.map(|i| i as i16 as i32 as u32);
        let cur = vals[c];
        let computed_32 = match name {
            "s_mov_b32" => s0(),
            "s_movk_i32" => simm,
            "s_not_b32" => s0().map(|a| !a),
            "s_brev_b32" => s0().map(u32::reverse_bits),
            "s_sext_i32_i8" => s0().map(|a| a as i8 as i32 as u32),
            "s_sext_i32_i16" => s0().map(|a| a as i16 as i32 as u32),
            "s_abs_i32" => s0().map(|a| (a as i32).wrapping_abs() as u32),
            "s_and_b32" => s0().zip(s1()).map(|(a, b)| a & b),
            "s_or_b32" => s0().zip(s1()).map(|(a, b)| a | b),
            "s_xor_b32" => s0().zip(s1()).map(|(a, b)| a ^ b),
            "s_andn2_b32" => s0().zip(s1()).map(|(a, b)| a & !b),
            "s_orn2_b32" => s0().zip(s1()).map(|(a, b)| a | !b),
            "s_nand_b32" => s0().zip(s1()).map(|(a, b)| !(a & b)),
            "s_nor_b32" => s0().zip(s1()).map(|(a, b)| !(a | b)),
            "s_xnor_b32" => s0().zip(s1()).map(|(a, b)| !(a ^ b)),
            "s_lshl_b32" => s0().zip(s1()).map(|(a, b)| a.wrapping_shl(b & 31)),
            "s_lshr_b32" => s0().zip(s1()).map(|(a, b)| a.wrapping_shr(b & 31)),
            "s_ashr_i32" => s0().zip(s1()).map(|(a, b)| ((a as i32).wrapping_shr(b & 31)) as u32),
            "s_add_u32" | "s_add_i32" => s0().zip(s1()).map(|(a, b)| a.wrapping_add(b)),
            "s_sub_u32" | "s_sub_i32" => s0().zip(s1()).map(|(a, b)| a.wrapping_sub(b)),
            "s_mul_i32" => s0().zip(s1()).map(|(a, b)| a.wrapping_mul(b)),
            "s_addk_i32" => cur.zip(simm).map(|(a, b)| a.wrapping_add(b)),
            "s_mulk_i32" => cur.zip(simm).map(|(a, b)| a.wrapping_mul(b)),
            "s_bfm_b32" => s0().zip(s1()).map(|(a, b)| {
                let n = a & 31;
                let off = b & 31;
                if n == 0 { 0 } else { ((1u32 << n) - 1).wrapping_shl(off) }
            }),
            "s_pack_ll_b32_b16" => s0().zip(s1()).map(|(a, b)| (a & 0xFFFF) | ((b & 0xFFFF) << 16)),
            "s_pack_lh_b32_b16" => s0().zip(s1()).map(|(a, b)| (a & 0xFFFF) | (b & 0xFFFF_0000)),
            "s_pack_hh_b32_b16" => s0().zip(s1()).map(|(a, b)| (a >> 16) | (b & 0xFFFF_0000)),
            _ => None,
        };
        if let Some(v) = computed_32 {
            out_pair = Some((c, v, None));
        } else if matches!(name, "s_mov_b64" | "s_and_b64" | "s_or_b64" | "s_xor_b64" | "s_not_b64")
            && c + 1 < 106
        {
            let a = src.first().and_then(|o| eval_const_u64(o, vals));
            let b = src.get(1).and_then(|o| eval_const_u64(o, vals));
            let res64 = match name {
                "s_mov_b64" => a,
                "s_not_b64" => a.map(|x| !x),
                "s_and_b64" => a.zip(b).map(|(x, y)| x & y),
                "s_or_b64" => a.zip(b).map(|(x, y)| x | y),
                "s_xor_b64" => a.zip(b).map(|(x, y)| x ^ y),
                _ => None,
            };
            if let Some(v64) = res64 {
                out_pair = Some((c, v64 as u32, Some((v64 >> 32) as u32)));
            }
        }
    }

    for (c, slot) in vals.iter_mut().enumerate().take(106) {
        if written[c] {
            *slot = None;
        }
    }
    if let Some((c, lo, hi)) = out_pair {
        vals[c] = Some(lo);
        if let Some(h) = hi
            && c + 1 < 106
        {
            vals[c + 1] = Some(h);
        }
    }
}

pub(crate) fn eval_literal_samplers(
    cfg: &Cfg,
    wave64: bool,
) -> std::collections::HashMap<usize, [u32; 4]> {
    let n = cfg.blocks.len();
    let mut ins: Vec<Option<[Option<u32>; 128]>> = vec![None; n];
    ins[0] = Some([None; 128]);
    let mut work = vec![0usize];
    while let Some(b) = work.pop() {
        let Some(mut st) = ins[b] else {
            continue;
        };
        for inst in &cfg.blocks[b].insts {
            step_const_vals(&mut st, inst, wave64);
        }
        for s in cfg.successors(b) {
            let changed = match &mut ins[s] {
                Some(cur) => {
                    let mut ch = false;
                    for (a, &x) in cur.iter_mut().zip(&st) {
                        if let Some(av) = *a
                            && x != Some(av)
                        {
                            *a = None;
                            ch = true;
                        }
                    }
                    ch
                }
                slot @ None => {
                    *slot = Some(st);
                    true
                }
            };
            if changed {
                work.push(s);
            }
        }
    }
    let mut out = std::collections::HashMap::new();
    for (b, blk) in cfg.blocks.iter().enumerate() {
        let Some(mut st) = ins[b] else {
            continue;
        };
        for inst in &blk.insts {
            if let Fields::Image {
                sampler: Some(Operand::Scalar { code, .. }),
                ..
            } = inst.fields(wave64)
            {
                let c = usize::from(code);
                if c + 3 < 106
                    && let (Some(w0), Some(w1), Some(w2), Some(w3)) =
                        (st[c], st[c + 1], st[c + 2], st[c + 3])
                {
                    out.insert(inst.offset, [w0, w1, w2, w3]);
                }
            }
            step_const_vals(&mut st, inst, wave64);
        }
    }
    out
}

#[derive(Clone, Copy)]
pub(crate) struct LaneReg {
    pub pure: bool,
}

pub(crate) fn const_lane(o: &Operand, wave64: bool) -> Option<u8> {
    let mask = if wave64 { 63 } else { 31 };
    let v = match *o {
        Operand::Const(c @ 128..=192) => u32::from(c - 128),
        Operand::Const(c @ 193..=208) => 0u32.wrapping_sub(u32::from(c - 192)),
        Operand::Literal(x) => x,
        _ => return None,
    };
    Some((v & mask) as u8)
}

pub(crate) fn lane_regs(cfg: &Cfg, wave64: bool) -> std::collections::HashMap<u8, LaneReg> {
    let mut regs: std::collections::HashMap<u8, LaneReg> = std::collections::HashMap::new();
    let insts = || cfg.blocks.iter().flat_map(|b| b.insts.iter());
    for inst in insts() {
        if inst.name() != Some("v_writelane_b32") {
            continue;
        }
        if let Fields::Valu(v) = inst.fields(wave64)
            && let Some(Operand::Vector { reg, .. }) = v.dst
            && const_lane(&v.src[1], wave64).is_some()
        {
            regs.insert(reg, LaneReg { pure: true });
        }
    }
    if regs.is_empty() {
        return regs;
    }
    for inst in insts() {
        let name = inst.name().unwrap_or("");
        let fields = inst.fields(wave64);
        let lane_op = match (&fields, name) {
            (Fields::Valu(v), "v_writelane_b32") => match v.dst {
                Some(Operand::Vector { reg, .. }) => Some((reg, const_lane(&v.src[1], wave64).is_some())),
                _ => None,
            },
            (Fields::Valu(v), "v_readlane_b32") => match v.src[0] {
                Operand::Vector { reg, .. } => Some((reg, const_lane(&v.src[1], wave64).is_some())),
                _ => None,
            },
            _ => None,
        };
        if let Some((reg, constant)) = lane_op {
            if !constant && let Some(r) = regs.get_mut(&reg) {
                r.pure = false;
            }
            continue;
        }
        let mut read = [false; 256];
        let mut write = [false; 256];
        vgpr_rw(&fields, name, &mut read, &mut write);
        for (reg, r) in regs.iter_mut() {
            if read[usize::from(*reg)] || write[usize::from(*reg)] {
                r.pure = false;
            }
        }
    }
    regs
}

pub(crate) fn region_reads(cfg: &Cfg, wave64: bool, pixel: bool, quads: bool, counted: bool) -> Vec<(usize, String, usize, String, u8)> {
    let mut found = Vec::new();
    if !cfg.modifies_exec {
        return found;
    }
    let states = analyze(cfg, wave64, pixel, counted, &super::rayquery::Plan::default());
    for blk in &cfg.blocks {
        let mut state = states.get(blk.id).cloned();
        let insts = &blk.insts;
        let mut i = 0;
        while i < insts.len() {
            let all = state.as_ref().is_some_and(|s| s.exec == ALL);
            let plan = if all { None } else { plan_region(insts, i, wave64, quads, false, false, false) };
            let Some(plan) = plan else {
                if let Some(s) = state.as_mut() {
                    s.step(&insts[i], wave64, pixel);
                }
                i += 1;
                continue;
            };
            let mut writer: [Option<usize>; 128] = [None; 128];
            for &r in &plan.region {
                let inst = &insts[r];
                let name = inst.name().unwrap_or("");
                let fields = inst.fields(wave64);
                let mut read = [false; 128];
                let mut written = [false; 128];
                collect_sgpr_rw(&fields, name, &mut read, &mut written);
                for c in 0..126 {
                    if read[c] && let Some(w) = writer[c] {
                        found.push((insts[w].offset, insts[w].name().unwrap_or("").to_owned(), inst.offset, name.to_owned(), c as u8));
                    }
                }
                for c in 0..126 {
                    if written[c] {
                        writer[c] = Some(r);
                    }
                }
            }
            if let Some(s) = state.as_mut() {
                for inst in &insts[i..plan.end] {
                    s.step(inst, wave64, pixel);
                }
            }
            i = plan.end;
        }
    }
    found
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct VgprSet(pub(crate) [u64; 4]);

impl VgprSet {
    pub(crate) const FULL: Self = Self([u64::MAX; 4]);

    #[inline]
    pub(crate) fn insert(&mut self, reg: u8) {
        self.0[usize::from(reg >> 6)] |= 1u64 << (reg & 63);
    }

    #[inline]
    pub(crate) fn contains(&self, reg: u8) -> bool {
        (self.0[usize::from(reg >> 6)] >> (reg & 63)) & 1 != 0
    }

    #[inline]
    pub(crate) fn union_with(&mut self, other: Self) -> bool {
        let mut changed = false;
        for i in 0..4 {
            let next = self.0[i] | other.0[i];
            if next != self.0[i] {
                self.0[i] = next;
                changed = true;
            }
        }
        changed
    }

    #[inline]
    pub(crate) fn union(self, other: Self) -> Self {
        Self([
            self.0[0] | other.0[0],
            self.0[1] | other.0[1],
            self.0[2] | other.0[2],
            self.0[3] | other.0[3],
        ])
    }
}

fn mark_vec(set: &mut VgprSet, op: &Operand) {
    if let Operand::Vector { reg, dwords } = *op {
        for k in 0..dwords.max(1) {
            if let Some(r) = reg.checked_add(k) {
                set.insert(r);
            }
        }
    }
}

/// `s_andn2_wrexec sR, sR` right after `s_and_saveexec sR, _` (the DXC loop-exit `exec &= ~mask`): it only narrows EXEC.
fn is_saveexec_andn2_narrow(insts: &[Instruction], ii: usize, wave64: bool) -> bool {
    if ii == 0 {
        return false;
    }
    let suffix = if wave64 { "_b64" } else { "_b32" };
    let cur = &insts[ii];
    let prev = &insts[ii - 1];
    let Some(cur_name) = cur.name().and_then(|n| n.strip_suffix(suffix)) else {
        return false;
    };
    let Some(prev_name) = prev.name().and_then(|n| n.strip_suffix(suffix)) else {
        return false;
    };
    if cur_name != "s_andn2_wrexec" || prev_name != "s_and_saveexec" {
        return false;
    }
    let (
        Fields::Sop { dst: Some(Operand::Scalar { code: c_dst, .. }), src: c_src, .. },
        Fields::Sop { dst: Some(Operand::Scalar { code: p_dst, .. }), .. },
    ) = (cur.fields(wave64), prev.fields(wave64))
    else {
        return false;
    };
    c_dst == p_dst && matches!(c_src.first(), Some(Operand::Scalar { code, .. }) if *code == c_dst)
}
fn widens_exec(fields: &Fields, name: &str, wave64: bool) -> bool {
    let mut read = [false; 128];
    let mut written = [false; 128];
    collect_sgpr_rw(fields, name, &mut read, &mut written);
    let exec_written = written[126]
        || (wave64 && written[127])
        || name.starts_with("v_cmpx_")
        || name.contains("saveexec")
        || name.contains("wrexec");
    if !exec_written {
        return false;
    }
    if name.starts_with("v_cmpx_") {
        return false;
    }
    let suffix = if wave64 { "_b64" } else { "_b32" };
    let base = name.strip_suffix(suffix);
    if matches!(base, Some("s_and_saveexec" | "s_andn1_saveexec")) {
        return false;
    }
    if let Fields::Sop {
        dst: Some(Operand::Scalar { code: 126, .. }),
        src,
        ..
    } = fields
    {
        let is_exec = |o: &Operand| matches!(o, Operand::Scalar { code: 126, .. });
        let is_zero = |o: &Operand| matches!(o, Operand::Const(128));
        match base {
            Some("s_and") if src.len() >= 2 && (is_exec(&src[0]) || is_exec(&src[1])) => {
                return false;
            }
            Some("s_andn2") if !src.is_empty() && is_exec(&src[0]) => {
                return false;
            }
            Some("s_mov") if !src.is_empty() && (is_exec(&src[0]) || is_zero(&src[0])) => {
                return false;
            }
            _ => {}
        }
    }
    true
}

/// What one instruction does to the live vector registers, whatever is live after it.
#[derive(Clone, Copy)]
struct VgprEffect {
    /// Relative register moves: everything is live before it.
    full: bool,
    reads: VgprSet,
    cross_reads: VgprSet,
    kills: VgprSet,
}

fn vgpr_effect(fields: &Fields, name: &str, quads: bool) -> VgprEffect {
    if name.starts_with("v_movrel") || name.starts_with("v_swaprel") {
        let none = VgprSet::default();
        return VgprEffect { full: true, reads: none, cross_reads: none, kills: none };
    }

    let mut reads = VgprSet::default();
    let mut cross_reads = VgprSet::default();
    let mut kills = VgprSet::default();

    match fields {
        Fields::Valu(v) => {
            let is_cross = v.dpp.is_some()
                || matches!(
                    name,
                    "v_readlane_b32"
                        | "v_readfirstlane_b32"
                        | "v_writelane_b32"
                        | "v_permlane16_b32"
                        | "v_permlanex16_b32"
                );
            for s in &v.src {
                mark_vec(&mut reads, s);
                if is_cross {
                    mark_vec(&mut cross_reads, s);
                }
            }
            if let Some(d) = &v.dst {
                let reads_dst = v.dpp.is_some()
                    || v.sdwa.is_some()
                    || matches!(
                        name,
                        "v_writelane_b32"
                            | "v_swap_b32"
                            | "v_permlane16_b32"
                            | "v_permlanex16_b32"
                            | "v_fmac_f32"
                            | "v_mac_f32"
                            | "v_mac_legacy_f32"
                            | "v_fmac_legacy_f32"
                            | "v_fmac_f16"
                            | "v_mac_f16"
                            | "v_fma_mixlo_f16"
                            | "v_fma_mixhi_f16"
                    )
                    || name.contains("dot2c")
                    || name.contains("dot4c")
                    || name.contains("dot8c");
                let dst_is_full_32 = !name.contains("16")
                    || name.starts_with("v_cvt_f32_")
                    || name.starts_with("v_cvt_pk_")
                    || name.starts_with("v_pack_b32_");
                if reads_dst || !dst_is_full_32 {
                    mark_vec(&mut reads, d);
                    if name == "v_writelane_b32" {
                        mark_vec(&mut cross_reads, d);
                    }
                } else {
                    mark_vec(&mut kills, d);
                }
            }
        }
        Fields::Vintrp { dst, src, .. } => {
            mark_vec(&mut reads, src);
            if matches!(name, "v_interp_p1_f32" | "v_interp_mov_f32") {
                mark_vec(&mut kills, dst);
            } else {
                mark_vec(&mut reads, dst);
            }
        }
        Fields::Ds { dst, addr, data, .. } => {
            let is_cross = matches!(name, "ds_swizzle_b32" | "ds_permute_b32" | "ds_bpermute_b32");
            if let Some(a) = addr {
                mark_vec(&mut reads, a);
                if is_cross {
                    mark_vec(&mut cross_reads, a);
                }
            }
            for d in data {
                mark_vec(&mut reads, d);
                if is_cross {
                    mark_vec(&mut cross_reads, d);
                }
            }
            if let Some(d) = dst {
                let full_read_dst = is_cross
                    || (name.starts_with("ds_read_") && !name.contains("_d16"));
                if full_read_dst {
                    mark_vec(&mut kills, d);
                } else {
                    mark_vec(&mut reads, d);
                }
            }
        }
        Fields::Buffer { data, addr, lds, tfe, .. } => {
            mark_vec(&mut reads, addr);
            if let Some(d) = data {
                let is_pure_load = !lds
                    && !tfe
                    && !name.contains("store")
                    && !name.contains("atomic")
                    && !name.contains("_d16")
                    && (name.starts_with("buffer_load_") || name.starts_with("tbuffer_load_"));
                if is_pure_load {
                    mark_vec(&mut kills, d);
                } else {
                    mark_vec(&mut reads, d);
                }
            }
        }
        Fields::Image { data, addr, dmask, d16, tfe, lwe, .. } => {
            let quad_addr = quads && reads_the_quad(fields, name);
            for a in addr {
                mark_vec(&mut reads, a);
                if quad_addr {
                    mark_vec(&mut cross_reads, a);
                }
            }
            let expected_dw = if name.starts_with("image_gather4") {
                4u8
            } else {
                dmask.count_ones() as u8
            };
            let is_pure_load = !d16
                && !tfe
                && !lwe
                && !name.contains("store")
                && !name.contains("atomic")
                && !name.contains("bvh")
                && matches!(data, Operand::Vector { dwords, .. } if *dwords == expected_dw && expected_dw > 0);
            if is_pure_load {
                mark_vec(&mut kills, data);
            } else {
                mark_vec(&mut reads, data);
            }
        }
        Fields::Flat { dst, addr, data, lds, .. } => {
            if let Some(a) = addr {
                mark_vec(&mut reads, a);
            }
            if let Some(d) = data {
                mark_vec(&mut reads, d);
            }
            if let Some(d) = dst {
                let is_pure_load = !lds
                    && !name.contains("store")
                    && !name.contains("atomic")
                    && !name.contains("_d16")
                    && (name.starts_with("global_load_")
                        || name.starts_with("flat_load_")
                        || name.starts_with("scratch_load_"));
                if is_pure_load {
                    mark_vec(&mut kills, d);
                } else {
                    mark_vec(&mut reads, d);
                }
            }
        }
        Fields::Exp { src, .. } => {
            for s in src.iter().flatten() {
                mark_vec(&mut reads, s);
            }
        }
        Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } => {}
    }
    VgprEffect { full: false, reads, cross_reads, kills }
}

/// Steps the live sets back over one instruction; returns the registers it kills.
fn apply_vgpr_effect(
    effect: &VgprEffect,
    live_curr: &mut VgprSet,
    live_after_widen: &mut VgprSet,
    exec_all_here: bool,
) -> VgprSet {
    if effect.full {
        *live_curr = VgprSet::FULL;
        *live_after_widen = VgprSet::FULL;
        return VgprSet::default();
    }
    let VgprEffect { reads, cross_reads, kills, .. } = *effect;
    for i in 0..4 {
        live_curr.0[i] &= !kills.0[i];
        if exec_all_here {
            live_after_widen.0[i] &= !kills.0[i];
        }
        live_curr.0[i] |= reads.0[i];
        live_after_widen.0[i] |= cross_reads.0[i];
    }
    kills
}

/// An instruction's part in [`vgpr_live_in`]'s walk, worked out once: the walk goes over a block
/// again each time a successor's sets grow, and decoding and naming each instruction anew on every
/// pass was most of the walk's time.
struct LiveStep {
    fields: Fields,
    /// The scalar registers it writes, a bit each.
    written: u128,
    narrow: bool,
    widens: bool,
    effect: VgprEffect,
}

pub(crate) fn vgpr_live_in(
    cfg: &Cfg,
    exec_in: &[ExecState],
    wave64: bool,
    pixel: bool,
    rq: &super::rayquery::Plan,
) -> Vec<VgprSet> {
    let n = cfg.blocks.len();
    if cfg.uses_dynamic_vgprs
        || cfg.blocks.iter().any(|b| {
            matches!(
                b.term,
                super::cfg::Terminator::Call { .. } | super::cfg::Terminator::IndirectJump { .. }
            )
        })
    {
        return vec![VgprSet::FULL; n];
    }
    let quads = pixel && derives_from_quads(cfg);
    let lanes = if wave64 { 2usize } else { 1 };
    let suffix = if wave64 { "_b64" } else { "_b32" };

    const MAX_SAVED: usize = 32;
    let mut exec_regs: Vec<u8> = Vec::new();
    let mut reg_to_slot: [Option<usize>; 106] = [None; 106];
    let mut add_slot = |code: u8| {
        if usize::from(code) + lanes <= 106
            && reg_to_slot[usize::from(code)].is_none()
            && exec_regs.len() < MAX_SAVED
        {
            let idx = exec_regs.len();
            exec_regs.push(code);
            reg_to_slot[usize::from(code)] = Some(idx);
        }
    };
    for blk in &cfg.blocks {
        for inst in &blk.insts {
            let Some(base) = inst.name().and_then(|nm| nm.strip_suffix(suffix)) else {
                continue;
            };
            if let Fields::Sop { dst, src, .. } = inst.fields(wave64) {
                match base {
                    "s_mov" => {
                        if matches!(dst, Some(Operand::Scalar { code: 126, .. })) {
                            if let Some(Operand::Scalar { code, .. }) = src.first() {
                                add_slot(*code);
                            }
                        } else if matches!(src.first(), Some(Operand::Scalar { code: 126, .. }))
                            && let Some(Operand::Scalar { code, .. }) = dst {
                                add_slot(code);
                            }
                    }
                    "s_and_saveexec" | "s_andn1_saveexec" | "s_andn2_wrexec" => {
                        if let Some(Operand::Scalar { code, .. }) = dst {
                            add_slot(code);
                        }
                    }
                    "s_andn2" => {
                        if matches!(dst, Some(Operand::Scalar { code: 126, .. }))
                            && src.len() >= 2
                            && matches!(src[1], Operand::Scalar { code: 126, .. })
                            && let Operand::Scalar { code, .. } = src[0] {
                                add_slot(code);
                            }
                    }
                    _ => {}
                }
            }
        }
    }
    let mut extra_regs: Vec<u8> = Vec::new();
    for blk in &cfg.blocks {
        for inst in &blk.insts {
            if inst.name().and_then(|nm| nm.strip_suffix(suffix)) == Some("s_mov")
                && let Fields::Sop {
                    dst: Some(Operand::Scalar { code: d, .. }),
                    src,
                    ..
                } = inst.fields(wave64)
                    && reg_to_slot.get(usize::from(d)).copied().flatten().is_some()
                        && let Some(Operand::Scalar { code: s, .. }) = src.first() {
                            extra_regs.push(*s);
                        }
        }
    }
    for code in extra_regs {
        if usize::from(code) + lanes <= 106
            && reg_to_slot[usize::from(code)].is_none()
            && exec_regs.len() < MAX_SAVED
        {
            let idx = exec_regs.len();
            exec_regs.push(code);
            reg_to_slot[usize::from(code)] = Some(idx);
        }
    }
    let k_saved = exec_regs.len();

    let mut inst_all: Vec<Vec<bool>> = Vec::with_capacity(n);
    for (bi, blk) in cfg.blocks.iter().enumerate() {
        let mut st = if !cfg.modifies_exec {
            None
        } else {
            exec_in.get(bi).cloned()
        };
        let mut flags = Vec::with_capacity(blk.insts.len());
        for inst in &blk.insts {
            let all = match &st {
                None => !pixel,
                Some(s) => s.exec == ALL,
            };
            flags.push(all);
            if let Some(s) = st.as_mut() {
                s.step(inst, wave64, pixel);
            }
        }
        inst_all.push(flags);
    }

    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for bi in 0..n {
        for s in cfg.successors(bi) {
            preds[s].push(bi);
        }
    }

    let mut in_curr = vec![VgprSet::default(); n];
    let mut in_widen = vec![VgprSet::default(); n];
    let mut in_saved: Vec<Vec<VgprSet>> = vec![vec![VgprSet::default(); k_saved]; n];
    let mut work: Vec<usize> = (0..n).rev().collect();
    let mut in_work = vec![true; n];
    let mut cur_saved = vec![VgprSet::default(); k_saved];

    let steps: Vec<Vec<LiveStep>> = cfg
        .blocks
        .iter()
        .map(|blk| {
            blk.insts
                .iter()
                .enumerate()
                .map(|(ii, inst)| {
                    let name = inst.name().unwrap_or("");
                    let fields = inst.fields(wave64);
                    let mut read = [false; 128];
                    let mut written = [false; 128];
                    collect_sgpr_rw(&fields, name, &mut read, &mut written);
                    LiveStep {
                        written: (0..128).filter(|&r| written[r]).fold(0, |bits, r| bits | 1u128 << r),
                        narrow: is_saveexec_andn2_narrow(&blk.insts, ii, wave64),
                        widens: widens_exec(&fields, name, wave64),
                        effect: vgpr_effect(&fields, name, quads),
                        fields,
                    }
                })
                .collect()
        })
        .collect();

    let rq_blocks: Vec<(VgprSet, u128)> = if rq.is_active() {
        (0..n)
            .map(|bi| {
                let mut sgpr_r = [false; 128];
                let mut vgpr_r = [false; 256];
                let mut scc_r = false;
                rq.collect_block_reads(bi, wave64, &mut sgpr_r, &mut vgpr_r, &mut scc_r);
                let mut reads = VgprSet::default();
                for (r, &used) in vgpr_r.iter().enumerate() {
                    if used {
                        reads.insert(r as u8);
                    }
                }
                let written = rq_sgpr_write_mask(rq, bi, wave64);
                (reads, written)
            })
            .collect()
    } else {
        Vec::new()
    };

    while let Some(bi) = work.pop() {
        in_work[bi] = false;
        let mut cur = VgprSet::default();
        let mut wid = VgprSet::default();
        for s in &mut cur_saved {
            *s = VgprSet::default();
        }
        for s in cfg.successors(bi) {
            cur.union_with(in_curr[s]);
            wid.union_with(in_widen[s]);
            for slot in 0..k_saved {
                cur_saved[slot].union_with(in_saved[s][slot]);
            }
        }
        let blk = &cfg.blocks[bi];
        for (ii, inst) in blk.insts.iter().enumerate().rev() {
            let step = &steps[bi][ii];
            let fields = &step.fields;
            let base = inst.name().and_then(|nm| nm.strip_suffix(suffix));

            let mut handled_exec = false;
            let mut handled_slot: Option<usize> = None;

            if step.narrow {
                if let Fields::Sop { dst: Some(Operand::Scalar { code, .. }), .. } = fields
                    && let Some(slot) = reg_to_slot.get(usize::from(*code)).copied().flatten() {
                        cur.union_with(cur_saved[slot]);
                        cur_saved[slot] = VgprSet::default();
                        handled_slot = Some(slot);
                    }
                handled_exec = true;
            } else if let Fields::Sop { dst, src, .. } = fields {
                match base {
                    Some("s_mov") => {
                        if matches!(dst, Some(Operand::Scalar { code: 126, .. })) {
                            if let Some(Operand::Scalar { code, .. }) = src.first()
                                && let Some(slot) = reg_to_slot.get(usize::from(*code)).copied().flatten() {
                                    cur_saved[slot].union_with(cur);
                                    cur = VgprSet::default();
                                    handled_exec = true;
                                }
                        } else if let (
                            Some(Operand::Scalar { code: d, .. }),
                            Some(Operand::Scalar { code: s, .. }),
                        ) = (dst, src.first())
                            && let Some(d_slot) = reg_to_slot.get(usize::from(*d)).copied().flatten() {
                                if *s == 126 {
                                    cur.union_with(cur_saved[d_slot]);
                                    cur_saved[d_slot] = VgprSet::default();
                                    handled_slot = Some(d_slot);
                                } else if let Some(s_slot) =
                                    reg_to_slot.get(usize::from(*s)).copied().flatten()
                                {
                                    if d_slot != s_slot {
                                        let moved = cur_saved[d_slot];
                                        cur_saved[d_slot] = VgprSet::default();
                                        cur_saved[s_slot].union_with(moved);
                                    }
                                    handled_slot = Some(d_slot);
                                }
                            }
                    }
                    Some("s_and_saveexec" | "s_andn1_saveexec") => {
                        if let Some(Operand::Scalar { code: d, .. }) = dst
                            && let Some(slot) = reg_to_slot.get(usize::from(*d)).copied().flatten() {
                                cur.union_with(cur_saved[slot]);
                                cur_saved[slot] = VgprSet::default();
                                handled_slot = Some(slot);
                            }
                        handled_exec = true;
                    }
                    Some("s_andn2") => {
                        if matches!(dst, Some(Operand::Scalar { code: 126, .. }))
                            && src.len() >= 2
                            && matches!(src[1], Operand::Scalar { code: 126, .. })
                        {
                            if let Operand::Scalar { code, .. } = src[0]
                                && let Some(slot) = reg_to_slot.get(usize::from(code)).copied().flatten() {
                                    cur_saved[slot].union_with(cur);
                                    cur = VgprSet::default();
                                    handled_exec = true;
                                }
                        } else if let Some(Operand::Scalar { code: d, .. }) = dst
                            && let Some(slot) = reg_to_slot.get(usize::from(*d)).copied().flatten()
                                && matches!(src.first(), Some(Operand::Scalar { code, .. }) if code == d) {
                                    handled_slot = Some(slot);
                                }
                    }
                    Some("s_and") => {
                        if let Some(Operand::Scalar { code: d, .. }) = dst
                            && let Some(slot) = reg_to_slot.get(usize::from(*d)).copied().flatten()
                                && src.len() >= 2
                                    && (matches!(src[0], Operand::Scalar { code, .. } if code == *d)
                                        || matches!(src[1], Operand::Scalar { code, .. } if code == *d))
                                {
                                    handled_slot = Some(slot);
                                }
                    }
                    Some("s_andn2_wrexec") => {
                        if let Some(Operand::Scalar { code: d, .. }) = dst
                            && matches!(src.first(), Some(Operand::Scalar { code, .. }) if code == d)
                                && let Some(slot) = reg_to_slot.get(usize::from(*d)).copied().flatten() {
                                    cur_saved[slot].union_with(cur);
                                    cur = VgprSet::default();
                                    handled_exec = true;
                                    handled_slot = Some(slot);
                                }
                    }
                    _ => {}
                }
            }

            if !handled_exec && step.widens {
                wid.union_with(cur);
            }
            for slot in 0..k_saved {
                if handled_slot == Some(slot) {
                    continue;
                }
                let r = usize::from(exec_regs[slot]);
                if (0..lanes).any(|k| step.written >> (r + k) & 1 != 0) {
                    wid.union_with(cur_saved[slot]);
                    cur_saved[slot] = VgprSet::default();
                }
            }

            let kills = apply_vgpr_effect(&step.effect, &mut cur, &mut wid, inst_all[bi][ii]);
            if inst_all[bi][ii] {
                for saved in &mut cur_saved {
                    for i in 0..4 {
                        saved.0[i] &= !kills.0[i];
                    }
                }
            }
        }
        // Lifted ray queries replace `blk.insts` at `by_header`, and merge snapshots run at
        // block entry before `blk.insts` (`lower_block_body`), reading inputs unconditionally.
        if let Some(&(rq_reads, rq_sgpr_written)) = rq_blocks.get(bi) {
            if rq_sgpr_written != 0 {
                for slot in 0..k_saved {
                    let r = usize::from(exec_regs[slot]);
                    if (0..lanes).any(|k| rq_sgpr_written >> (r + k) & 1 != 0) {
                        wid.union_with(cur_saved[slot]);
                        cur_saved[slot] = VgprSet::default();
                    }
                }
            }
            cur.union_with(rq_reads);
            wid.union_with(rq_reads);
        }
        let mut changed = in_curr[bi].union_with(cur) | in_widen[bi].union_with(wid);
        for slot in 0..k_saved {
            if in_saved[bi][slot].union_with(cur_saved[slot]) {
                changed = true;
            }
        }
        if changed {
            for &p in &preds[bi] {
                if !in_work[p] {
                    in_work[p] = true;
                    work.push(p);
                }
            }
        }
    }

    (0..n)
        .map(|bi| {
            let mut total = in_curr[bi].union(in_widen[bi]);
            for &saved in &in_saved[bi][..k_saved] {
                total.union_with(saved);
            }
            total
        })
        .collect()
}
