
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::ShaderError;
use crate::gfx10::{self, Encoding, Fields, Flow, Instruction, NULL, Operand};

/// The SGPRs a program reads before it writes them: read in the entry block before a write there
/// that `always_runs`, or read anywhere else with no such write in the entry block.
fn live_in_sgprs(
    entry: &[Instruction],
    wave64: bool,
    read_sgprs: &[bool; 128],
    always_runs: impl Fn(&Instruction) -> bool,
) -> [bool; 106] {
    let mut live_in = [false; 106];
    let mut written = [false; 106];
    for inst in entry {
        let mut r = [false; 128];
        let mut w = [false; 128];
        collect_sgpr_rw(&inst.fields(wave64), inst.name().unwrap_or(""), &mut r, &mut w);
        let always = always_runs(inst);
        for s in 0..106 {
            if r[s] && !written[s] {
                live_in[s] = true;
            }
            if w[s] && always {
                written[s] = true;
            }
        }
    }
    for s in 0..106 {
        if read_sgprs[s] && !written[s] {
            live_in[s] = true;
        }
    }
    live_in
}

/// The branch condition "the merged program running is one of `mask`" ([`Cfg::guard_variants`]).
pub(crate) fn variant_cond(mask: u32) -> &'static str {
    static NAMES: std::sync::Mutex<Option<HashMap<u32, &'static str>>> = std::sync::Mutex::new(None);
    let mut names = NAMES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    names
        .get_or_insert_with(HashMap::new)
        .entry(mask)
        .or_insert_with(|| Box::leak(format!("variant_{mask:08x}").into_boxed_str()))
}

/// The mask of a [`variant_cond`] condition.
pub(crate) fn variant_of(cond_op: &str) -> Option<u32> {
    u32::from_str_radix(cond_op.strip_prefix("variant_")?, 16).ok()
}

#[derive(Debug, Clone)]
pub enum Terminator {
    Jump(usize),
    Branch {
        cond_op: &'static str,
        taken: usize,
        not_taken: usize,
    },
    Call {
        dst_sgpr: u8,
        target: usize,
        ret_block: usize,
    },
    IndirectJump {
        src_sgpr: u8,
    },
    End,
}

#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub id: usize,
    pub offset: usize,
    pub insts: Vec<Instruction>,
    pub term: Terminator,
}

#[derive(Debug, Clone)]
pub struct Cfg {
    pub blocks: Vec<BasicBlock>,
    pub offset_to_block: HashMap<usize, usize>,
    pub modifies_exec: bool,
    pub uses_dynamic_vgprs: bool,
    pub uses_lds: bool,
    pub uses_scratch: bool,
    pub max_vgpr: u16,
    pub max_sgpr: u8,
    pub read_sgprs: [bool; 128],
    pub read_vgprs: [bool; 256],
    pub live_in_sgprs: [bool; 106],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Region {
    Block(usize),
    Seq(Vec<Region>),
    If {
        header: usize,
        cond_op: &'static str,
        then_body: Box<Region>,
        else_body: Option<Box<Region>>,
    },
    End(usize),
    Loop(Box<Region>),
    Break,
    Continue,
    Return,
    Exit(u32),
    Dispatch(Vec<Region>),
}

#[derive(Debug, Clone)]
pub struct SmPlan {
    pub entries: Vec<usize>,
    pub bodies: Vec<SmRegion>,
}

#[derive(Debug, Clone)]
pub enum SmRegion {
    Chain { blocks: Vec<usize>, tail: SmTail },
}

#[derive(Debug, Clone)]
pub enum SmTail {
    DispatchJump(u32),
    DispatchBranch {
        cond_op: &'static str,
        taken: u32,
        not_taken: u32,
    },
    DispatchCall {
        dst_sgpr: u8,
        target: u32,
        ret_pc: u32,
    },
    DispatchIndirect {
        src_sgpr: u8,
    },
    MergeBreak,
    InlineIf {
        cond_op: &'static str,
        invert_cond: bool,
        then_region: Box<SmRegion>,
        else_region: Option<Box<SmRegion>>,
        cont: Box<SmRegion>,
    },
}

fn full_mask_u64(len: usize) -> u64 {
    if len == 0 {
        0
    } else if len >= 64 {
        u64::MAX
    } else {
        (1u64 << len) - 1
    }
}

#[allow(clippy::too_many_arguments)]
fn build_interval_region(
    cfg: &Cfg,
    preds: &[Vec<usize>],
    start: usize,
    hi_ex: usize,
    exit_block: usize,
    base: usize,
    used_mask: &mut u64,
    depth: usize,
) -> Option<SmRegion> {
    if depth > 24 {
        return None;
    }
    let mut blocks = Vec::new();
    let mut u = start;
    loop {
        if u == exit_block {
            return Some(SmRegion::Chain {
                blocks,
                tail: SmTail::MergeBreak,
            });
        }
        if u < base || u >= hi_ex || (u - base) >= 64 {
            return None;
        }
        let bit = 1u64 << (u - base);
        if (*used_mask & bit) != 0 {
            return None;
        }
        *used_mask |= bit;
        blocks.push(u);

        match cfg.blocks[u].term {
            Terminator::Jump(t) => {
                if t == exit_block {
                    return Some(SmRegion::Chain {
                        blocks,
                        tail: SmTail::MergeBreak,
                    });
                }
                if t == u + 1 && t < hi_ex && preds[t].as_slice() == [u] {
                    u = t;
                    continue;
                }
                return None;
            }
            Terminator::Branch {
                cond_op,
                taken,
                not_taken,
            } => {
                if taken == not_taken {
                    if taken == exit_block {
                        return Some(SmRegion::Chain {
                            blocks,
                            tail: SmTail::MergeBreak,
                        });
                    }
                    if taken == u + 1 && taken < hi_ex && preds[taken].as_slice() == [u] {
                        u = taken;
                        continue;
                    }
                    return None;
                }

                let two_sided_cand = if not_taken == u + 1 && taken > not_taken {
                    Some((not_taken, taken, true))
                } else if taken == u + 1 && not_taken > taken {
                    Some((taken, not_taken, false))
                } else {
                    None
                };
                if let Some((lo, hi, inv)) = two_sided_cand
                    && hi < hi_ex
                    && let Terminator::Jump(sub_merge) = cfg.blocks[hi - 1].term
                {
                    let sub_hi = if sub_merge == exit_block {
                        hi_ex
                    } else if sub_merge > hi && sub_merge < hi_ex {
                        sub_merge
                    } else {
                        0
                    };
                    if sub_hi > hi
                        && preds[hi].as_slice() == [u]
                        && (lo..hi).all(|x| {
                            preds[x]
                                .iter()
                                .all(|&p| p == u || (lo <= p && p < x))
                        })
                        && (hi..sub_hi).all(|x| {
                            preds[x]
                                .iter()
                                .all(|&p| p == u || (hi <= p && p < x))
                        })
                        && (sub_merge == exit_block
                            || preds[sub_merge]
                                .iter()
                                .all(|&p| (lo..sub_hi).contains(&p)))
                    {
                        let saved = *used_mask;
                        if let (Some(then_r), Some(else_r), Some(cont)) = (
                            build_interval_region(
                                cfg,
                                preds,
                                lo,
                                hi,
                                sub_merge,
                                base,
                                used_mask,
                                depth + 1,
                            ),
                            build_interval_region(
                                cfg,
                                preds,
                                hi,
                                sub_hi,
                                sub_merge,
                                base,
                                used_mask,
                                depth + 1,
                            ),
                            if sub_merge == exit_block {
                                Some(SmRegion::Chain {
                                    blocks: Vec::new(),
                                    tail: SmTail::MergeBreak,
                                })
                            } else {
                                build_interval_region(
                                    cfg,
                                    preds,
                                    sub_merge,
                                    hi_ex,
                                    exit_block,
                                    base,
                                    used_mask,
                                    depth + 1,
                                )
                            },
                        ) {
                            return Some(SmRegion::Chain {
                                blocks,
                                tail: SmTail::InlineIf {
                                    cond_op,
                                    invert_cond: inv,
                                    then_region: Box::new(then_r),
                                    else_region: Some(Box::new(else_r)),
                                    cont: Box::new(cont),
                                },
                            });
                        }
                        *used_mask = saved;
                    }
                }

                let one_sided_cand = if not_taken == u + 1 && taken > not_taken {
                    Some((not_taken, taken, true))
                } else if taken == u + 1 && not_taken > taken {
                    Some((taken, not_taken, false))
                } else {
                    None
                };
                if let Some((body_start, sub_merge, inv)) = one_sided_cand {
                    let body_hi = if sub_merge == exit_block {
                        hi_ex
                    } else if sub_merge > body_start && sub_merge < hi_ex {
                        sub_merge
                    } else {
                        0
                    };
                    if body_hi >= body_start
                        && (body_start..body_hi).all(|x| {
                            preds[x]
                                .iter()
                                .all(|&p| p == u || (body_start <= p && p < x))
                        })
                        && (sub_merge == exit_block
                            || preds[sub_merge]
                                .iter()
                                .all(|&p| p == u || (body_start..body_hi).contains(&p)))
                    {
                        let saved = *used_mask;
                        if let (Some(then_r), Some(cont)) = (
                            build_interval_region(
                                cfg,
                                preds,
                                body_start,
                                body_hi,
                                sub_merge,
                                base,
                                used_mask,
                                depth + 1,
                            ),
                            if sub_merge == exit_block {
                                Some(SmRegion::Chain {
                                    blocks: Vec::new(),
                                    tail: SmTail::MergeBreak,
                                })
                            } else {
                                build_interval_region(
                                    cfg,
                                    preds,
                                    sub_merge,
                                    hi_ex,
                                    exit_block,
                                    base,
                                    used_mask,
                                    depth + 1,
                                )
                            },
                        ) {
                            return Some(SmRegion::Chain {
                                blocks,
                                tail: SmTail::InlineIf {
                                    cond_op,
                                    invert_cond: inv,
                                    then_region: Box::new(then_r),
                                    else_region: None,
                                    cont: Box::new(cont),
                                },
                            });
                        }
                        *used_mask = saved;
                    }
                }
                return None;
            }
            Terminator::End | Terminator::Call { .. } | Terminator::IndirectJump { .. } => {
                return None;
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum CfgPlan {
    SingleBlock,
    Structured(Region),
    StateMachine,
}

#[derive(Debug, Clone, Default)]
pub struct BarrierPaths {
    pub barriers: usize,
    pub uneven: Vec<(usize, Vec<u32>)>,
    pub ends: Vec<u32>,
    pub in_loops: bool,
}

impl BarrierPaths {
    pub fn even(&self) -> bool {
        self.uneven.is_empty() && self.ends.len() <= 1
    }
}

fn touches_memory(inst: &Instruction) -> bool {
    match inst.encoding {
        Encoding::Smem | Encoding::Mubuf | Encoding::Mtbuf | Encoding::Mimg | Encoding::Flat | Encoding::Global | Encoding::Scratch => true,
        Encoding::Ds => !matches!(inst.name(), Some("ds_swizzle_b32" | "ds_permute_b32" | "ds_bpermute_b32")),
        _ => false,
    }
}

impl Cfg {
    pub fn build(code: &[u8], wave64: bool, hint_vgprs: u16) -> Result<Self, ShaderError> {
        Self::from_decoded(gfx10::decode(code)?, code.len(), wave64, hint_vgprs)
    }

    pub(super) fn from_decoded(list: Vec<Instruction>, len: usize, wave64: bool, hint_vgprs: u16) -> Result<Self, ShaderError> {
        if list.is_empty() {
            return Ok(Self {
                blocks: vec![BasicBlock {
                    id: 0,
                    offset: 0,
                    insts: Vec::new(),
                    term: Terminator::End,
                }],
                offset_to_block: HashMap::from([(0, 0)]),
                modifies_exec: false,
                uses_dynamic_vgprs: false,
                uses_lds: false,
                uses_scratch: false,
                max_vgpr: hint_vgprs.max(4),
                max_sgpr: 0,
                read_sgprs: [false; 128],
                read_vgprs: [false; 256],
                live_in_sgprs: [false; 106],
            });
        }

        let mut flows = Vec::with_capacity(list.len());
        let mut leaders = vec![0usize];
        for (i, inst) in list.iter().enumerate() {
            let flow = gfx10::control(inst, len, |at| {
                list[..list.partition_point(|x| x.offset < at)].last()
            })?;
            if let Flow::Jump(t) | Flow::Branch(t) = flow {
                leaders.push(t);
            }
            if flow != Flow::Next
                && let Some(next) = list.get(i + 1)
            {
                leaders.push(next.offset);
            }
            flows.push(flow);
        }
        leaders.sort_unstable();
        leaders.dedup();

        let offset_to_block: HashMap<usize, usize> = leaders
            .iter()
            .enumerate()
            .map(|(i, &off)| (off, i))
            .collect();

        let mut blocks: Vec<BasicBlock> = leaders
            .iter()
            .enumerate()
            .map(|(id, &offset)| BasicBlock {
                id,
                offset,
                insts: Vec::new(),
                term: Terminator::End,
            })
            .collect();

        let next_offsets: Vec<Option<usize>> = (0..list.len())
            .map(|i| list.get(i + 1).map(|n| n.offset))
            .collect();

        let mut modifies_exec = false;
        let mut uses_dynamic_vgprs = false;
        let mut uses_lds = false;
        let mut uses_scratch = false;
        let mut max_vgpr = hint_vgprs;
        let mut max_sgpr: u8 = 0;
        let mut read_sgprs = [false; 128];
        let mut read_vgprs = [false; 256];

        for ((inst, flow), next_off) in list.into_iter().zip(flows).zip(next_offsets) {
            let b = leaders.partition_point(|&l| l <= inst.offset) - 1;
            let name = inst.name().unwrap_or("");
            let fields = inst.fields(wave64);

            scan_inst_metadata(
                &inst,
                &fields,
                name,
                &mut modifies_exec,
                &mut uses_dynamic_vgprs,
                &mut uses_lds,
                &mut uses_scratch,
                &mut max_vgpr,
                &mut max_sgpr,
                &mut read_sgprs,
                &mut read_vgprs,
            );

            let is_term = flow != Flow::Next
                || next_off.is_none_or(|n| offset_to_block.contains_key(&n));

            match (inst.encoding, name, flow) {
                (Encoding::Sopp, "s_branch", Flow::Jump(t)) => {
                    blocks[b].term = Terminator::Jump(offset_to_block[&t]);
                    continue;
                }
                (Encoding::Sopp, n, Flow::Branch(t)) if n.starts_with("s_cbranch_") => {
                    let taken = offset_to_block[&t];
                    let not_taken = next_off
                        .and_then(|o| offset_to_block.get(&o).copied())
                        .unwrap_or(taken);
                    blocks[b].term = Terminator::Branch {
                        cond_op: n,
                        taken,
                        not_taken,
                    };
                    continue;
                }
                (
                    Encoding::Sopp,
                    "s_endpgm" | "s_endpgm_saved" | "s_endpgm_ordered_ps_done" | "s_code_end",
                    _,
                ) => {
                    blocks[b].term = Terminator::End;
                    continue;
                }
                (Encoding::Sopk, "s_call_b64", Flow::Branch(t)) => {
                    let dst_sgpr = match fields {
                        Fields::Sop {
                            dst: Some(Operand::Scalar { code, .. }),
                            ..
                        } => code,
                        _ => 0,
                    };
                    let target = offset_to_block[&t];
                    let ret_block = next_off
                        .and_then(|o| offset_to_block.get(&o).copied())
                        .unwrap_or(usize::MAX);
                    blocks[b].term = Terminator::Call {
                        dst_sgpr,
                        target,
                        ret_block,
                    };
                    continue;
                }
                (Encoding::Sop1, "s_setpc_b64", Flow::Jump(t)) => {
                    blocks[b].term = Terminator::Jump(offset_to_block[&t]);
                    continue;
                }
                (Encoding::Sop1, "s_setpc_b64", Flow::Stop) => {
                    let src_sgpr = match fields {
                        Fields::Sop { ref src, .. } => match src.first() {
                            Some(&Operand::Scalar { code, .. }) => code,
                            _ => 0,
                        },
                        _ => 0,
                    };
                    blocks[b].term = Terminator::IndirectJump { src_sgpr };
                    continue;
                }
                _ => {}
            }

            blocks[b].insts.push(inst);

            if is_term {
                blocks[b].term = match flow {
                    Flow::Next => match next_off.and_then(|o| offset_to_block.get(&o).copied()) {
                        Some(nb) => Terminator::Jump(nb),
                        None => Terminator::End,
                    },
                    Flow::Jump(t) => Terminator::Jump(offset_to_block[&t]),
                    Flow::Branch(t) => {
                        let taken = offset_to_block[&t];
                        let not_taken = next_off
                            .and_then(|o| offset_to_block.get(&o).copied())
                            .unwrap_or(taken);
                        Terminator::Branch {
                            cond_op: "s_cbranch_scc1",
                            taken,
                            not_taken,
                        }
                    }
                    Flow::Stop => Terminator::End,
                };
            }
        }

        let live_in_sgprs = live_in_sgprs(&blocks[0].insts, wave64, &read_sgprs, |_| true);

        Ok(Self {
            blocks,
            offset_to_block,
            modifies_exec,
            uses_dynamic_vgprs,
            uses_lds,
            uses_scratch,
            max_vgpr: max_vgpr.min(256),
            max_sgpr: max_sgpr.min(106),
            read_sgprs,
            read_vgprs,
            live_in_sgprs,
        })
    }

    pub fn split_paired_w64_blocks(&mut self, barriers_left_out: &HashSet<usize>) {
        if self.blocks.is_empty() {
            return;
        }
        let is_exec_narrow = |inst: &Instruction| -> bool {
            let Some(name) = inst.name() else {
                return false;
            };
            name.starts_with("v_cmpx_")
                || name.ends_with("_saveexec_b64")
                || name.ends_with("_wrexec_b64")
        };
        let is_waterfall_rfl = |insts: &[Instruction], idx: usize| -> bool {
            let Fields::Valu(v) = insts[idx].fields(true) else {
                return false;
            };
            let (Some(Operand::Scalar { code: sk, .. }), Some(Operand::Vector { reg: vk, .. })) =
                (v.dst, v.src.first().copied())
            else {
                return false;
            };
            let sk_c = sk & 0x7F;
            let mut j = idx + 1;
            while j < insts.len() {
                let n = insts[j].name().unwrap_or("");
                if n == "s_nop" || n.starts_with("s_waitcnt") {
                    j += 1;
                } else {
                    break;
                }
            }
            let Some(next) = insts.get(j) else {
                return false;
            };
            if !matches!(next.name(), Some("v_cmpx_eq_i32" | "v_cmpx_eq_u32")) {
                return false;
            }
            let Fields::Valu(cv) = next.fields(true) else {
                return false;
            };
            cv.src.len() >= 2
                && matches!(
                    (cv.src[0], cv.src[1]),
                    (Operand::Scalar { code: sc, .. }, Operand::Vector { reg: vr, .. })
                        | (Operand::Vector { reg: vr, .. }, Operand::Scalar { code: sc, .. })
                        if (sc & 0x7F) == sk_c && vr == vk
                )
        };

        let mut plan: Vec<Vec<usize>> = Vec::with_capacity(self.blocks.len());
        let mut any_split = false;
        for blk in &self.blocks {
            let len = blk.insts.len();
            let mut cuts = Vec::new();
            let term_is_exec_br = matches!(
                blk.term,
                Terminator::Branch {
                    cond_op: "s_cbranch_execz" | "s_cbranch_execnz",
                    ..
                }
            );
            for (k, inst) in blk.insts.iter().enumerate() {
                let name = inst.name().unwrap_or("");
                if name == "s_barrier" && !barriers_left_out.contains(&inst.offset) {
                    if k > 0 {
                        cuts.push(k);
                    }
                    if k + 1 < len {
                        cuts.push(k + 1);
                    }
                } else if name == "v_readfirstlane_b32"
                    && k + 1 < len
                    && !is_waterfall_rfl(&blk.insts, k)
                {
                    let mut m = k + 1;
                    while m < len && blk.insts[m].name() == Some("v_readfirstlane_b32") {
                        m += 1;
                    }
                    if m == k + 1 {
                        let suffix_narrows =
                            term_is_exec_br || blk.insts[k + 1..].iter().any(is_exec_narrow);
                        if suffix_narrows {
                            cuts.push(k + 1);
                        }
                    }
                }
            }
            cuts.sort_unstable();
            cuts.dedup();
            if !cuts.is_empty() {
                any_split = true;
            }
            plan.push(cuts);
        }
        if !any_split {
            return;
        }

        let mut old_to_new = Vec::with_capacity(self.blocks.len());
        let mut cur = 0usize;
        for cuts in &plan {
            old_to_new.push(cur);
            cur += cuts.len() + 1;
        }
        let remap = |b: usize| -> usize { old_to_new.get(b).copied().unwrap_or(b) };

        let old_blocks = std::mem::take(&mut self.blocks);
        let mut new_blocks = Vec::with_capacity(cur);
        for (blk, cuts) in old_blocks.into_iter().zip(plan) {
            let final_term = match blk.term {
                Terminator::Jump(t) => Terminator::Jump(remap(t)),
                Terminator::Branch {
                    cond_op,
                    taken,
                    not_taken,
                } => Terminator::Branch {
                    cond_op,
                    taken: remap(taken),
                    not_taken: remap(not_taken),
                },
                Terminator::Call {
                    dst_sgpr,
                    target,
                    ret_block,
                } => Terminator::Call {
                    dst_sgpr,
                    target: remap(target),
                    ret_block: remap(ret_block),
                },
                other => other,
            };
            if cuts.is_empty() {
                let id = new_blocks.len();
                new_blocks.push(BasicBlock {
                    id,
                    offset: blk.offset,
                    insts: blk.insts,
                    term: final_term,
                });
                continue;
            }
            let mut insts = blk.insts;
            let mut start = 0usize;
            let mut last_off = blk.offset;
            for cut in cuts {
                let take = cut - start;
                let rest = insts.split_off(take);
                let chunk = std::mem::replace(&mut insts, rest);
                let id = new_blocks.len();
                let off = chunk.first().map_or(last_off, |i| i.offset);
                last_off = off;
                new_blocks.push(BasicBlock {
                    id,
                    offset: off,
                    insts: chunk,
                    term: Terminator::Jump(id + 1),
                });
                start = cut;
            }
            let id2 = new_blocks.len();
            let off2 = insts.first().map_or(last_off, |i| i.offset);
            new_blocks.push(BasicBlock {
                id: id2,
                offset: off2,
                insts,
                term: final_term,
            });
        }
        self.offset_to_block.clear();
        for blk in &new_blocks {
            self.offset_to_block.insert(blk.offset, blk.id);
        }
        self.blocks = new_blocks;
    }

    /// Merged programs: every run of instructions that belongs to some of the programs only
    /// becomes a block of its own, entered through an empty block that branches on the program
    /// running ([`variant_cond`]). Analyses then see that the run may not execute. A branch or end
    /// that belongs to some programs only ends its block for those programs alone: the block
    /// branches on the program running to an empty block that ends as the instruction does, or on
    /// to the next block, where the other programs go on.
    pub(crate) fn guard_variants(&mut self, variants: &super::Variants) -> Result<(), super::SpirvError> {
        let inside: HashSet<usize> = self.blocks.iter().flat_map(|b| b.insts.iter().map(|i| i.offset)).collect();
        let mut term_masks: Vec<Option<(usize, u32)>> = vec![None; self.blocks.len()];
        for &(at, mask) in variants.0.iter().filter(|&&(at, _)| !inside.contains(&(at as usize))) {
            let at = at as usize;
            let b = self.blocks.partition_point(|blk| blk.offset <= at).checked_sub(1);
            let Some(b) = b.filter(|&b| b + 1 < self.blocks.len()) else {
                return Err(super::SpirvError::Lowering(format!(
                    "the instruction at {at:#x} belongs to some merged programs only and ends the program"
                )));
            };
            let block = &self.blocks[b];
            let end = block.insts.last().map_or(block.offset, |i| i.offset + 4 * i.words.len());
            if at != end || term_masks[b].is_some() {
                return Err(super::SpirvError::Lowering(format!(
                    "no merged program terminator at {at:#x}"
                )));
            }
            term_masks[b] = Some((at, mask));
        }
        // A write in the entry block that only some programs make leaves the others' start value live.
        if let Some(entry) = self.blocks.first() {
            self.live_in_sgprs = live_in_sgprs(&entry.insts, false, &self.read_sgprs, |i| variants.mask(i.offset).is_none());
        }
        // Per block, its pieces in order: (mask of a guarded run or None, instructions).
        let mut plan: Vec<Vec<(Option<u32>, Vec<Instruction>)>> = Vec::with_capacity(self.blocks.len());
        let mut count = 0;
        let old_blocks = std::mem::take(&mut self.blocks);
        let mut terms = Vec::with_capacity(old_blocks.len());
        let mut offsets = Vec::with_capacity(old_blocks.len());
        for blk in old_blocks {
            let mut pieces: Vec<(Option<u32>, Vec<Instruction>)> = Vec::new();
            for inst in blk.insts {
                let mask = variants.mask(inst.offset);
                match pieces.last_mut() {
                    Some((m, insts)) if *m == mask => insts.push(inst),
                    _ => pieces.push((mask, vec![inst])),
                }
            }
            // A run that ends the block is skipped to the block's own end, an empty block.
            if pieces.last().is_none_or(|(m, _)| m.is_some()) {
                pieces.push((None, Vec::new()));
            }
            count += pieces.iter().map(|(m, _)| if m.is_some() { 2 } else { 1 }).sum::<usize>() + usize::from(term_masks[plan.len()].is_some());
            plan.push(pieces);
            terms.push(blk.term);
            offsets.push(blk.offset);
        }
        let mut old_to_new = Vec::with_capacity(plan.len());
        let mut cur = 0usize;
        for (pieces, guarded) in plan.iter().zip(&term_masks) {
            old_to_new.push(cur);
            cur += pieces.iter().map(|(m, _)| if m.is_some() { 2 } else { 1 }).sum::<usize>() + usize::from(guarded.is_some());
        }
        let remap = |b: usize| -> usize { old_to_new.get(b).copied().unwrap_or(b) };
        let mut blocks = Vec::with_capacity(count);
        for (old, ((pieces, term), offset)) in plan.into_iter().zip(terms).zip(offsets).enumerate() {
            let last = pieces.len() - 1;
            let guarded = term_masks[old];
            let mut term = Some(match term {
                Terminator::Jump(t) => Terminator::Jump(remap(t)),
                Terminator::Branch { cond_op, taken, not_taken } => {
                    Terminator::Branch { cond_op, taken: remap(taken), not_taken: remap(not_taken) }
                }
                Terminator::Call { dst_sgpr, target, ret_block } => {
                    Terminator::Call { dst_sgpr, target: remap(target), ret_block: remap(ret_block) }
                }
                other => other,
            });
            for (k, (mask, insts)) in pieces.into_iter().enumerate() {
                let at = if k == 0 { offset } else { insts.first().map_or(offset, |i| i.offset) };
                let next = blocks.len() + if mask.is_some() { 2 } else { 1 };
                let term = match guarded {
                    _ if k < last => Terminator::Jump(next),
                    Some((_, mask)) => Terminator::Branch { cond_op: variant_cond(mask), taken: next, not_taken: remap(old + 1) },
                    None => term.take().unwrap_or(Terminator::End),
                };
                if let Some(mask) = mask {
                    let id = blocks.len();
                    blocks.push(BasicBlock {
                        id,
                        offset: at,
                        insts: Vec::new(),
                        term: Terminator::Branch { cond_op: variant_cond(mask), taken: id + 1, not_taken: next },
                    });
                    blocks.push(BasicBlock { id: id + 1, offset: at, insts, term });
                } else {
                    let id = blocks.len();
                    blocks.push(BasicBlock { id, offset: at, insts, term });
                }
            }
            // The last piece is never a guarded run, so it branches to this block as `next`.
            if let Some((at, _)) = guarded {
                let id = blocks.len();
                blocks.push(BasicBlock { id, offset: at, insts: Vec::new(), term: term.take().unwrap_or(Terminator::End) });
            }
        }
        self.offset_to_block.clear();
        for blk in &blocks {
            self.offset_to_block.entry(blk.offset).or_insert(blk.id);
        }
        self.blocks = blocks;
        Ok(())
    }

    pub fn plan(&self) -> CfgPlan {
        if self.blocks.len() == 1 && matches!(self.blocks[0].term, Terminator::End) {
            return CfgPlan::SingleBlock;
        }
        match self.structure() {
            Ok(region) => CfgPlan::Structured(region),
            Err(_) => CfgPlan::StateMachine,
        }
    }

    pub(crate) fn plan_with_returns(&self) -> CfgPlan {
        if self.blocks.len() > 1
            && let Ok(mut builder) = Structurizer::new(self)
        {
            builder.direct_returns = true;
            if let Ok(region) = builder.top() {
                return CfgPlan::Structured(region);
            }
        }
        self.plan()
    }

    pub(crate) fn successors(&self, b: usize) -> Vec<usize> {
        match self.blocks[b].term {
            Terminator::Jump(t) => vec![t],
            Terminator::Branch {
                taken, not_taken, ..
            } => {
                if taken == not_taken {
                    vec![taken]
                } else {
                    vec![taken, not_taken]
                }
            }
            Terminator::Call {
                target, ret_block, ..
            } => {
                if ret_block < self.blocks.len() {
                    vec![target, ret_block]
                } else {
                    vec![target]
                }
            }
            Terminator::IndirectJump { .. } | Terminator::End => vec![],
        }
    }

    pub fn barrier_paths(&self, left_out: &HashSet<usize>) -> BarrierPaths {
        let n = self.blocks.len();
        let mut at: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); n];
        at[0].insert(0);
        let mut paths = BarrierPaths::default();
        let mut ends = BTreeSet::new();
        for b in 0..n {
            let mut counts = std::mem::take(&mut at[b]);
            for inst in &self.blocks[b].insts {
                if inst.name() != Some("s_barrier") || left_out.contains(&inst.offset) {
                    continue;
                }
                paths.barriers += 1;
                if counts.len() > 1 {
                    paths.uneven.push((inst.offset, counts.iter().copied().collect()));
                }
                counts = counts.iter().map(|c| c + 1).collect();
            }
            if matches!(self.blocks[b].term, Terminator::End) {
                ends.extend(counts.iter().copied());
                continue;
            }
            for s in self.successors(b) {
                if s > b {
                    at[s].extend(counts.iter().copied());
                } else if (s..=b).any(|l| self.blocks[l].insts.iter().any(|i| i.name() == Some("s_barrier"))) {
                    paths.in_loops = true;
                }
            }
        }
        paths.ends = ends.into_iter().collect();
        paths
    }

    pub fn group_splits(&self, wave64: bool, uniform_in: &[bool; 128]) -> Vec<(usize, &'static str)> {
        let n = self.blocks.len();
        let wave = |name: &str| {
            name.starts_with("s_getreg") || name.starts_with("s_sendmsg") || name.starts_with("s_memtime") || name.starts_with("s_memrealtime")
        };
        let reads_scc = |name: &str| {
            name.starts_with("s_cselect") || name.starts_with("s_cmov") || name.starts_with("s_addc") || name.starts_with("s_subb") || name.starts_with("s_cbranch_scc")
        };
        let mut entry: Vec<Option<([bool; 128], bool)>> = vec![None; n];
        let mut start = [false; 128];
        for (c, u) in uniform_in.iter().enumerate().take(108) {
            start[c] = !u;
        }
        start[126] = true;
        start[127] = true;
        entry[0] = Some((start, false));
        let mut out: Vec<Option<([bool; 128], bool)>> = vec![None; n];
        let mut changed = true;
        while changed {
            changed = false;
            for b in 0..n {
                let Some((mut taint, mut scc)) = entry[b] else {
                    continue;
                };
                for inst in &self.blocks[b].insts {
                    let name = inst.name().unwrap_or("");
                    let fields = inst.fields(wave64);
                    let mut read = [false; 128];
                    let mut written = [false; 128];
                    collect_sgpr_rw(&fields, name, &mut read, &mut written);
                    let lanes = matches!(inst.encoding, Encoding::Vop1 | Encoding::Vop2 | Encoding::Vopc | Encoding::Vop3 | Encoding::Vop3p);
                    let from = lanes || wave(name) || (0..128).any(|c| read[c] && taint[c]) || (reads_scc(name) && scc);
                    for c in 0..126 {
                        if written[c] {
                            taint[c] = from;
                        }
                    }
                    if matches!(inst.encoding, Encoding::Sop2 | Encoding::Sopc | Encoding::Sopk)
                        || (inst.encoding == Encoding::Sop1 && !name.starts_with("s_mov") && !name.starts_with("s_cmov"))
                    {
                        scc = from;
                    }
                }
                let succs = self.successors(b);
                if out[b] != Some((taint, scc)) {
                    out[b] = Some((taint, scc));
                }
                for s in succs {
                    let merged = match entry[s] {
                        None => (taint, scc),
                        Some((t, c)) => {
                            let mut m = t;
                            for k in 0..128 {
                                m[k] |= taint[k];
                            }
                            (m, c || scc)
                        }
                    };
                    if entry[s] != Some(merged) {
                        entry[s] = Some(merged);
                        changed = true;
                    }
                }
            }
        }
        let own = |b: usize| self.blocks[b].insts.iter().filter(|i| i.name() == Some("s_barrier")).count() as u32;
        let mut rest: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); n];
        for b in (0..n).rev() {
            let forward: Vec<usize> = self.successors(b).into_iter().filter(|&s| s > b).collect();
            rest[b] = if forward.is_empty() {
                BTreeSet::from([own(b)])
            } else {
                forward.iter().flat_map(|&s| rest[s].iter().map(|r| r + own(b))).collect()
            };
        }
        let loops: Vec<(usize, usize)> = (0..n)
            .flat_map(|b| self.successors(b).into_iter().filter(move |&s| s <= b).map(move |s| (s, b)))
            .filter(|&(head, latch)| (head..=latch).any(|l| own(l) > 0))
            .collect();
        let mut splits = Vec::new();
        for b in 0..n {
            let Terminator::Branch { cond_op, taken, not_taken } = self.blocks[b].term else {
                continue;
            };
            let Some((taint, scc)) = out[b] else {
                continue;
            };
            let varies = match cond_op {
                "s_cbranch_scc0" | "s_cbranch_scc1" => scc,
                "s_cbranch_vccz" | "s_cbranch_vccnz" => taint[106] || taint[107],
                c if variant_of(c).is_some() => false,
                _ => true,
            };
            if !varies {
                continue;
            }
            let uneven = taken > b && not_taken > b && rest[taken] != rest[not_taken];
            let in_loop = loops.iter().any(|&(head, latch)| (head..=latch).contains(&b) && [taken, not_taken].iter().any(|&s| b == latch || !(head..=latch).contains(&s)));
            if uneven || in_loop {
                splits.push((self.blocks[b].insts.last().map_or(self.blocks[b].offset, |i| i.offset), cond_op));
            }
        }
        splits
    }

    pub fn barriers_left_out(&self) -> HashSet<usize> {
        let none = HashSet::new();
        let console = self.barrier_paths(&none);
        if console.even() || console.in_loops {
            return none;
        }
        let n = self.blocks.len();
        let unknown = |b: usize| match self.blocks[b].term {
            Terminator::IndirectJump { .. } => true,
            Terminator::Call { ret_block, .. } => ret_block >= n,
            _ => false,
        };
        let mut touches = vec![false; n];
        for b in (0..n).rev() {
            touches[b] = unknown(b)
                || self.blocks[b].insts.iter().any(touches_memory)
                || self.successors(b).into_iter().any(|s| s <= b || touches[s]);
        }
        let touches_after = |b: usize| unknown(b) || self.successors(b).into_iter().any(|s| s <= b || touches[s]);
        let mut left_out = HashSet::new();
        for (b, block) in self.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                if inst.name() == Some("s_barrier")
                    && !block.insts[i + 1..].iter().any(touches_memory)
                    && !touches_after(b)
                {
                    left_out.insert(inst.offset);
                }
            }
        }
        if self.barrier_paths(&left_out).even() { left_out } else { none }
    }

    pub(crate) fn structure(&self) -> Result<Region, &'static str> {
        Structurizer::new(self)?.top()
    }

    pub fn plan_state_machine(&self) -> SmPlan {
        let n = self.blocks.len();
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for b in 0..n {
            for s in self.successors(b) {
                if s < n && !preds[s].contains(&b) {
                    preds[s].push(b);
                }
            }
        }

        let mut pinned = vec![false; n];
        if n > 0 {
            pinned[0] = true;
        }
        for b in 0..n {
            for &p in &preds[b] {
                if p >= b {
                    pinned[b] = true;
                }
            }
            if let Terminator::Call {
                target, ret_block, ..
            } = self.blocks[b].term
            {
                if target < n {
                    pinned[target] = true;
                }
                if ret_block < n {
                    pinned[ret_block] = true;
                }
            }
        }

        let mut queued = vec![false; n];
        let mut claimed = vec![false; n];
        let mut queue = VecDeque::new();
        if n > 0 {
            queued[0] = true;
            queue.push_back(0);
        }

        fn enqueue_target(
            n: usize,
            queued: &mut [bool],
            queue: &mut VecDeque<usize>,
            target: usize,
        ) {
            if target < n && !queued[target] {
                queued[target] = true;
                queue.push_back(target);
            }
        }

        #[allow(clippy::too_many_arguments)]
        fn build_entry_chain(
            cfg: &Cfg,
            start: usize,
            preds: &[Vec<usize>],
            pinned: &[bool],
            claimed: &mut [bool],
            queued: &mut [bool],
            queue: &mut VecDeque<usize>,
            depth: usize,
        ) -> SmRegion {
            let n = cfg.blocks.len();
            let interval_clean = |start_b: usize, stop_b: usize, claimed_slice: &[bool]| -> bool {
                if start_b >= stop_b || stop_b > n || (stop_b - start_b) > 64 {
                    return false;
                }
                (start_b..stop_b).all(|x| !pinned[x] && !claimed_slice[x])
            };

            let mut blocks = vec![start];
            let mut cur = start;
            while let Terminator::Jump(next) = cfg.blocks[cur].term {
                if next > cur
                    && next < n
                    && !pinned[next]
                    && !claimed[next]
                    && preds[next].as_slice() == [cur]
                {
                    claimed[next] = true;
                    blocks.push(next);
                    cur = next;
                } else {
                    break;
                }
            }

            let tail = match cfg.blocks[cur].term {
                Terminator::End => SmTail::DispatchJump(u32::MAX),
                Terminator::Jump(t) => {
                    enqueue_target(n, queued, queue, t);
                    SmTail::DispatchJump(t as u32)
                }
                Terminator::Call {
                    dst_sgpr,
                    target,
                    ret_block,
                } => {
                    enqueue_target(n, queued, queue, target);
                    let ret_pc = if ret_block < n {
                        enqueue_target(n, queued, queue, ret_block);
                        ret_block as u32
                    } else {
                        u32::MAX
                    };
                    SmTail::DispatchCall {
                        dst_sgpr,
                        target: target as u32,
                        ret_pc,
                    }
                }
                Terminator::IndirectJump { src_sgpr } => SmTail::DispatchIndirect { src_sgpr },
                Terminator::Branch {
                    cond_op,
                    taken,
                    not_taken,
                } => {
                    if taken == not_taken {
                        enqueue_target(n, queued, queue, taken);
                        SmTail::DispatchJump(taken as u32)
                    } else {
                        let mut resolved: Option<SmTail> = None;

                        let two_sided = if depth < 24 && not_taken == cur + 1 && taken > not_taken {
                            Some((not_taken, taken, true))
                        } else if depth < 24 && taken == cur + 1 && not_taken > taken {
                            Some((taken, not_taken, false))
                        } else {
                            None
                        };
                        if let Some((lo, hi, inv)) = two_sided
                            && hi < n
                            && let Terminator::Jump(merge) = cfg.blocks[hi - 1].term
                            && merge > hi
                            && interval_clean(lo, merge, claimed)
                            && preds[lo].as_slice() == [cur]
                            && preds[hi].as_slice() == [cur]
                            && (lo..hi).all(|x| {
                                preds[x]
                                    .iter()
                                    .all(|&p| p == cur || (lo <= p && p < x))
                                    && match cfg.blocks[x].term {
                                        Terminator::Jump(t) => (x < t && t < hi) || t == merge,
                                        Terminator::Branch {
                                            taken: bt,
                                            not_taken: bf,
                                            ..
                                        } => {
                                            ((x < bt && bt < hi) || bt == merge)
                                                && ((x < bf && bf < hi) || bf == merge)
                                        }
                                        _ => false,
                                    }
                            })
                            && (hi..merge).all(|x| {
                                preds[x]
                                    .iter()
                                    .all(|&p| p == cur || (hi <= p && p < x))
                                    && match cfg.blocks[x].term {
                                        Terminator::Jump(t) => x < t && t <= merge,
                                        Terminator::Branch {
                                            taken: bt,
                                            not_taken: bf,
                                            ..
                                        } => x < bt && bt <= merge && x < bf && bf <= merge,
                                        _ => false,
                                    }
                            })
                        {
                            let mut used_mask = 0u64;
                            if let (Some(then_r), Some(else_r)) = (
                                build_interval_region(
                                    cfg,
                                    preds,
                                    lo,
                                    hi,
                                    merge,
                                    lo,
                                    &mut used_mask,
                                    0,
                                ),
                                build_interval_region(
                                    cfg,
                                    preds,
                                    hi,
                                    merge,
                                    merge,
                                    lo,
                                    &mut used_mask,
                                    0,
                                ),
                            ) && used_mask == full_mask_u64(merge - lo)
                            {
                                claimed[lo..merge].fill(true);
                                let cont = if depth + 1 < 24
                                    && merge < n
                                    && !pinned[merge]
                                    && !claimed[merge]
                                    && preds[merge]
                                        .iter()
                                        .all(|&p| (lo..merge).contains(&p))
                                {
                                    claimed[merge] = true;
                                    build_entry_chain(
                                        cfg,
                                        merge,
                                        preds,
                                        pinned,
                                        claimed,
                                        queued,
                                        queue,
                                        depth + 1,
                                    )
                                } else {
                                    enqueue_target(n, queued, queue, merge);
                                    SmRegion::Chain {
                                        blocks: Vec::new(),
                                        tail: SmTail::DispatchJump(merge as u32),
                                    }
                                };
                                resolved = Some(SmTail::InlineIf {
                                    cond_op,
                                    invert_cond: inv,
                                    then_region: Box::new(then_r),
                                    else_region: Some(Box::new(else_r)),
                                    cont: Box::new(cont),
                                });
                            }
                        }

                        if resolved.is_none()
                            && let Some((body_start, merge, inv)) =
                                if depth < 24 && not_taken == cur + 1 && taken > not_taken {
                                    Some((not_taken, taken, true))
                                } else if depth < 24 && taken == cur + 1 && not_taken > taken {
                                    Some((taken, not_taken, false))
                                } else {
                                    None
                                }
                            && interval_clean(body_start, merge, claimed)
                            && preds[body_start].as_slice() == [cur]
                            && (body_start..merge).all(|x| {
                                preds[x]
                                    .iter()
                                    .all(|&p| p == cur || (body_start <= p && p < x))
                                    && match cfg.blocks[x].term {
                                        Terminator::Jump(t) => x < t && t <= merge,
                                        Terminator::Branch {
                                            taken: bt,
                                            not_taken: bf,
                                            ..
                                        } => x < bt && bt <= merge && x < bf && bf <= merge,
                                        _ => false,
                                    }
                            })
                        {
                            let mut used_mask = 0u64;
                            if let Some(then_r) = build_interval_region(
                                cfg,
                                preds,
                                body_start,
                                merge,
                                merge,
                                body_start,
                                &mut used_mask,
                                0,
                            ) && used_mask == full_mask_u64(merge - body_start)
                            {
                                claimed[body_start..merge].fill(true);
                                let cont = if depth + 1 < 24
                                    && merge < n
                                    && !pinned[merge]
                                    && !claimed[merge]
                                    && preds[merge].iter().all(|&p| {
                                        p == cur || (body_start..merge).contains(&p)
                                    }) {
                                    claimed[merge] = true;
                                    build_entry_chain(
                                        cfg,
                                        merge,
                                        preds,
                                        pinned,
                                        claimed,
                                        queued,
                                        queue,
                                        depth + 1,
                                    )
                                } else {
                                    enqueue_target(n, queued, queue, merge);
                                    SmRegion::Chain {
                                        blocks: Vec::new(),
                                        tail: SmTail::DispatchJump(merge as u32),
                                    }
                                };
                                resolved = Some(SmTail::InlineIf {
                                    cond_op,
                                    invert_cond: inv,
                                    then_region: Box::new(then_r),
                                    else_region: None,
                                    cont: Box::new(cont),
                                });
                            }
                        }

                        if let Some(r) = resolved {
                            r
                        } else {
                            enqueue_target(n, queued, queue, taken);
                            enqueue_target(n, queued, queue, not_taken);
                            SmTail::DispatchBranch {
                                cond_op,
                                taken: taken as u32,
                                not_taken: not_taken as u32,
                            }
                        }
                    }
                }
            };

            SmRegion::Chain { blocks, tail }
        }

        let mut built: Vec<(usize, SmRegion)> = Vec::new();
        while let Some(entry) = queue.pop_front() {
            if claimed[entry] {
                continue;
            }
            claimed[entry] = true;
            let body = build_entry_chain(
                self,
                entry,
                &preds,
                &pinned,
                &mut claimed,
                &mut queued,
                &mut queue,
                0,
            );
            built.push((entry, body));
        }
        built.sort_by_key(|(entry, _)| *entry);
        let (entries, bodies) = built.into_iter().unzip();
        SmPlan { entries, bodies }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_inst_metadata(
    inst: &Instruction,
    fields: &Fields,
    name: &str,
    modifies_exec: &mut bool,
    uses_dynamic_vgprs: &mut bool,
    uses_lds: &mut bool,
    uses_scratch: &mut bool,
    max_vgpr: &mut u16,
    max_sgpr: &mut u8,
    read_sgprs: &mut [bool; 128],
    read_vgprs: &mut [bool; 256],
) {
    if matches!(
        name,
        "v_movrels_b32" | "v_movreld_b32" | "v_movrelsd_b32" | "v_movrelsd_2_b32" | "v_swaprel_b32"
    ) {
        *uses_dynamic_vgprs = true;
    }
    if name.starts_with("v_cmpx_")
        || name.contains("_saveexec_")
        || name.contains("_wrexec_")
        || name == "s_wqm_b32"
        || name == "s_wqm_b64"
    {
        *modifies_exec = true;
    }
    if inst.encoding == Encoding::Scratch || name.starts_with("scratch_") {
        *uses_scratch = true;
    }
    if inst.encoding == Encoding::Ds
        && !matches!(
            name,
            "ds_swizzle_b32" | "ds_permute_b32" | "ds_bpermute_b32" | "ds_nop"
        )
    {
        *uses_lds = true;
    }

    let mut touch_op = |op: &Operand, is_read: bool, is_write: bool| match *op {
        Operand::Scalar { code, dwords } => {
            for k in 0..dwords {
                let c = code.saturating_add(k);
                if (c == 126 || c == 127)
                    && is_write {
                        *modifies_exec = true;
                    }
                if (c as usize) < 128 && is_read {
                    read_sgprs[c as usize] = true;
                }
                if c < 106 {
                    *max_sgpr = (*max_sgpr).max(c + 1);
                }
            }
        }
        Operand::Vector { reg, dwords } => {
            for k in 0..dwords {
                let r = u16::from(reg) + u16::from(k);
                if r < 256 {
                    if is_read {
                        read_vgprs[r as usize] = true;
                    }
                    *max_vgpr = (*max_vgpr).max(r + 1);
                }
            }
        }
        _ => {}
    };

    match fields {
        Fields::Sop { dst, src, .. } => {
            for s in src {
                touch_op(s, true, false);
            }
            if let Some(d) = dst {
                touch_op(d, false, true);
            }
            if inst.encoding == Encoding::Sopk
                && let Some(d) = dst
                && !matches!(name, "s_movk_i32" | "s_getreg_b32" | "s_call_b64")
            {
                touch_op(d, true, false);
            }
        }
        Fields::Sopp { .. } => {}
        Fields::Smem {
            data,
            base,
            soffset,
            ..
        } => {
            touch_op(base, true, false);
            touch_op(soffset, true, false);
            if let Some(d) = data {
                let is_store = name.contains("_store_") || name.contains("_atomic_");
                touch_op(d, is_store, !is_store || name.contains("_atomic_"));
            }
        }
        Fields::Valu(v) => {
            for s in &v.src {
                touch_op(s, true, false);
            }
            if let Some(d) = &v.dst {
                touch_op(d, true, true);
            }
            if let Some(c) = &v.carry {
                touch_op(c, false, true);
            }
        }
        Fields::Vintrp { dst, src, attr } => {
            touch_op(src, true, false);
            touch_op(attr, true, false);
            touch_op(dst, true, true);
        }
        Fields::Ds {
            dst, addr, data, ..
        } => {
            if let Some(a) = addr {
                touch_op(a, true, false);
            }
            for d in data {
                touch_op(d, true, false);
            }
            if let Some(d) = dst {
                touch_op(d, false, true);
            }
        }
        Fields::Buffer {
            data,
            addr,
            rsrc,
            soffset,
            lds,
            ..
        } => {
            if *lds {
                *uses_lds = true;
            }
            touch_op(addr, true, false);
            touch_op(rsrc, true, false);
            touch_op(soffset, true, false);
            if let Some(d) = data {
                let is_store = name.contains("_store_") || name.contains("_atomic_");
                touch_op(d, is_store, !is_store || name.contains("_atomic_"));
            }
        }
        Fields::Image {
            data,
            addr,
            rsrc,
            sampler,
            ..
        } => {
            for a in addr {
                touch_op(a, true, false);
            }
            touch_op(rsrc, true, false);
            if let Some(s) = sampler {
                touch_op(s, true, false);
            }
            let is_store = name.starts_with("image_store") || name.starts_with("image_atomic");
            touch_op(data, is_store, !is_store || name.starts_with("image_atomic"));
        }
        Fields::Flat {
            dst,
            addr,
            data,
            saddr,
            lds,
            ..
        } => {
            if *lds {
                *uses_lds = true;
            }
            if let Some(a) = addr {
                touch_op(a, true, false);
            }
            if let Some(s) = saddr {
                touch_op(s, true, false);
            }
            if let Some(d) = data {
                touch_op(d, true, false);
            }
            if let Some(d) = dst {
                touch_op(d, false, true);
            }
        }
        Fields::Exp { src, .. } => {
            for s in src.iter().flatten() {
                touch_op(s, true, false);
            }
        }
    }
}

pub(crate) fn collect_sgpr_rw(fields: &Fields, name: &str, read: &mut [bool; 128], write: &mut [bool; 128]) {
    let mark = |op: &Operand, arr: &mut [bool; 128]| {
        let (code, dwords) = match *op {
            Operand::Scalar { code, dwords } => (code, dwords),
            Operand::Const(251) => (106, 2),
            _ => return,
        };
        for k in 0..dwords {
            let c = code.saturating_add(k) as usize;
            if c < 128 {
                arr[c] = true;
            }
        }
    };
    match fields {
        Fields::Sop { dst, src, imm } => {
            for s in src {
                mark(s, read);
            }
            if let Some(d) = dst {
                let keeps = name.starts_with("s_bitset") || name.starts_with("s_cmov");
                if keeps || imm.is_some() && !matches!(name, "s_movk_i32" | "s_getreg_b32" | "s_call_b64") {
                    mark(d, read);
                }
                mark(d, write);
            }
        }
        Fields::Smem {
            data,
            base,
            soffset,
            ..
        } => {
            mark(base, read);
            mark(soffset, read);
            if let Some(d) = data {
                if name.contains("_store_") || name.contains("_atomic_") {
                    mark(d, read);
                }
                if !name.contains("_store_") {
                    mark(d, write);
                }
            }
        }
        Fields::Valu(v) => {
            for s in &v.src {
                mark(s, read);
            }
            if let Some(d) = &v.dst {
                mark(d, write);
            }
            if let Some(c) = &v.carry {
                mark(c, write);
            }
        }
        Fields::Buffer { rsrc, soffset, .. } => {
            mark(rsrc, read);
            mark(soffset, read);
        }
        Fields::Image { rsrc, sampler, .. } => {
            mark(rsrc, read);
            if let Some(s) = sampler {
                mark(s, read);
            }
        }
        Fields::Flat { saddr: Some(s), .. } => mark(s, read),
        _ => {}
    }
}

pub(crate) fn inst_reads_scc(fields: &Fields, name: &str) -> bool {
    if matches!(
        name,
        "s_cmov_b32"
            | "s_cmov_b64"
            | "s_cmovk_i32"
            | "s_cselect_b32"
            | "s_cselect_b64"
            | "s_addc_u32"
            | "s_subb_u32"
    ) {
        return true;
    }
    match fields {
        Fields::Sop { src, .. } => src.iter().any(|o| matches!(o, Operand::Const(253))),
        Fields::Valu(v) => v.src.iter().any(|o| matches!(o, Operand::Const(253))),
        Fields::Buffer { soffset, .. } | Fields::Smem { soffset, .. } => {
            matches!(soffset, Operand::Const(253))
        }
        _ => false,
    }
}

pub(crate) fn inst_writes_scc(name: &str) -> bool {
    matches!(
        name,
        "s_add_u32"
            | "s_add_i32"
            | "s_sub_u32"
            | "s_sub_i32"
            | "s_addc_u32"
            | "s_subb_u32"
            | "s_addk_i32"
            | "s_min_i32"
            | "s_min_u32"
            | "s_max_i32"
            | "s_max_u32"
            | "s_abs_i32"
            | "s_absdiff_i32"
            | "s_lshl1_add_u32"
            | "s_lshl2_add_u32"
            | "s_lshl3_add_u32"
            | "s_lshl4_add_u32"
            | "s_and_b32"
            | "s_or_b32"
            | "s_xor_b32"
            | "s_andn2_b32"
            | "s_orn2_b32"
            | "s_nand_b32"
            | "s_nor_b32"
            | "s_xnor_b32"
            | "s_not_b32"
            | "s_and_b64"
            | "s_or_b64"
            | "s_xor_b64"
            | "s_andn2_b64"
            | "s_orn2_b64"
            | "s_nand_b64"
            | "s_nor_b64"
            | "s_xnor_b64"
            | "s_not_b64"
            | "s_wqm_b32"
            | "s_wqm_b64"
            | "s_quadmask_b32"
            | "s_quadmask_b64"
            | "s_lshl_b32"
            | "s_lshr_b32"
            | "s_ashr_i32"
            | "s_lshl_b64"
            | "s_lshr_b64"
            | "s_ashr_i64"
            | "s_bfe_u32"
            | "s_bfe_i32"
            | "s_bfe_u64"
            | "s_bfe_i64"
            | "s_bcnt1_i32_b32"
            | "s_bcnt0_i32_b32"
            | "s_bcnt1_i32_b64"
            | "s_bcnt0_i32_b64"
    ) || name.contains("_saveexec_")
        || name.contains("_wrexec_")
        || name.starts_with("s_cmp_")
        || name.starts_with("s_cmpk_")
        || name.starts_with("s_bitcmp0_")
        || name.starts_with("s_bitcmp1_")
}

pub(crate) fn collect_sgpr_rw_with_implicit(
    fields: &Fields,
    name: &str,
    wave64: bool,
    read: &mut [bool; 128],
    write: &mut [bool; 128],
) {
    collect_sgpr_rw(fields, name, read, write);
    let mark_pair = |arr: &mut [bool; 128], base: usize| {
        arr[base] = true;
        if wave64 {
            arr[base + 1] = true;
        }
    };
    if let Fields::Valu(v) = fields {
        if v.carry.is_none() && name.contains("_co_") {
            mark_pair(write, 106);
        }
        if name.starts_with("v_div_fmas_") {
            mark_pair(read, 106);
        }
    }
    let scan_consts = |ops: &[Operand], r: &mut [bool; 128]| {
        for o in ops {
            match *o {
                Operand::Const(251) => mark_pair(r, 106),
                Operand::Const(252) => mark_pair(r, 126),
                _ => {}
            }
        }
    };
    match fields {
        Fields::Sop { src, .. } => scan_consts(src, read),
        Fields::Valu(v) => scan_consts(&v.src, read),
        Fields::Buffer { soffset, .. } | Fields::Smem { soffset, .. } => {
            scan_consts(std::slice::from_ref(soffset), read);
        }
        _ => {}
    }
}

pub(crate) fn collect_liveness_rw(
    inst: &Instruction,
    fields: &Fields,
    name: &str,
    wave64: bool,
    read: &mut [bool; 128],
    write: &mut [bool; 128],
) -> (bool, bool) {
    collect_sgpr_rw_with_implicit(fields, name, wave64, read, write);
    let mark_pair = |arr: &mut [bool; 128], base: usize| {
        arr[base] = true;
        if wave64 {
            arr[base + 1] = true;
        }
    };
    if name.starts_with("v_cmpx_") || name.contains("_saveexec_") || name.contains("_wrexec_") {
        mark_pair(read, 126);
        mark_pair(write, 126);
    }
    if matches!(
        inst.encoding,
        Encoding::Vop1
            | Encoding::Vop2
            | Encoding::Vopc
            | Encoding::Vop3
            | Encoding::Vop3p
            | Encoding::Vintrp
            | Encoding::Ds
            | Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Mimg
            | Encoding::Flat
            | Encoding::Global
            | Encoding::Scratch
            | Encoding::Exp
    ) {
        mark_pair(read, 126);
    }
    if name.starts_with("s_sendmsg")
        || name.starts_with("v_movrel")
        || name.starts_with("v_swaprel")
        || name.starts_with("ds_gws")
        || matches!(name, "ds_append" | "ds_consume")
        || name.starts_with("s_set_gpr_idx")
    {
        read[124] = true;
    }
    if name.starts_with("s_movrel") {
        read[124] = true;
        for slot in &mut read[..106] {
            *slot = true;
        }
        // Dynamic write target is unknown; never kill live SGPRs on `s_movrel*`.
        for slot in &mut write[..106] {
            *slot = false;
        }
    }
    (inst_reads_scc(fields, name), inst_writes_scc(name))
}

impl Cfg {
    pub(crate) fn compute_sgpr_liveness(
        &self,
        wave64: bool,
        mut extra_block_reads: impl FnMut(usize, &mut [bool; 128], &mut bool),
    ) -> (Vec<[bool; 128]>, Vec<[bool; 128]>, Vec<bool>, Vec<bool>) {
        let n = self.blocks.len();
        let mut live_in = vec![[false; 128]; n];
        let mut live_out = vec![[false; 128]; n];
        let mut scc_in = vec![false; n];
        let mut scc_out = vec![false; n];
        if n == 0 {
            return (live_in, live_out, scc_in, scc_out);
        }

        let mut blk_use = vec![[false; 128]; n];
        let mut blk_def = vec![[false; 128]; n];
        let mut blk_scc_use = vec![false; n];
        let mut blk_scc_def = vec![false; n];

        for (b, blk) in self.blocks.iter().enumerate() {
            let mut u = [false; 128];
            let mut d = [false; 128];
            let mut su = false;
            let mut sd = false;
            extra_block_reads(b, &mut u, &mut su);
            for inst in &blk.insts {
                let name = inst.name().unwrap_or("");
                let fields = inst.fields(wave64);
                let mut r = [false; 128];
                let mut w = [false; 128];
                let (sr, sw) = collect_liveness_rw(inst, &fields, name, wave64, &mut r, &mut w);
                for c in 0..128 {
                    if r[c] && !d[c] {
                        u[c] = true;
                    }
                    if w[c] {
                        d[c] = true;
                    }
                }
                if sr && !sd {
                    su = true;
                }
                if sw {
                    sd = true;
                }
            }
            match blk.term {
                Terminator::Branch { cond_op, .. } => match cond_op {
                    "s_cbranch_scc0" | "s_cbranch_scc1" => {
                        if !sd {
                            su = true;
                        }
                    }
                    "s_cbranch_vccz" | "s_cbranch_vccnz" => {
                        if !d[106] {
                            u[106] = true;
                        }
                        if wave64 && !d[107] {
                            u[107] = true;
                        }
                    }
                    "s_cbranch_execz" | "s_cbranch_execnz" => {
                        if !d[126] {
                            u[126] = true;
                        }
                        if wave64 && !d[127] {
                            u[127] = true;
                        }
                    }
                    _ => {}
                },
                Terminator::IndirectJump { src_sgpr } => {
                    for k in 0..2u8 {
                        let c = src_sgpr.saturating_add(k) as usize;
                        if c < 128 && !d[c] {
                            u[c] = true;
                        }
                    }
                }
                Terminator::Call { dst_sgpr, .. } => {
                    for k in 0..2u8 {
                        let c = dst_sgpr.saturating_add(k) as usize;
                        if c < 128 {
                            d[c] = true;
                        }
                    }
                }
                Terminator::Jump(_) | Terminator::End => {}
            }
            blk_use[b] = u;
            blk_def[b] = d;
            blk_scc_use[b] = su;
            blk_scc_def[b] = sd;
        }

        let call_ret_blocks: Vec<usize> = self
            .blocks
            .iter()
            .filter_map(|blk| match blk.term {
                Terminator::Call { ret_block, .. } if ret_block < n => Some(ret_block),
                _ => None,
            })
            .collect();
        let succs: Vec<Vec<usize>> = (0..n)
            .map(|b| match self.blocks[b].term {
                Terminator::IndirectJump { .. } => call_ret_blocks.clone(),
                _ => self.successors(b),
            })
            .collect();
        let mut changed = true;
        while changed {
            changed = false;
            for b in (0..n).rev() {
                let mut out = if matches!(self.blocks[b].term, Terminator::IndirectJump { .. })
                    && call_ret_blocks.is_empty()
                {
                    [true; 128]
                } else {
                    [false; 128]
                };
                let mut sout = matches!(self.blocks[b].term, Terminator::IndirectJump { .. })
                    && call_ret_blocks.is_empty();
                for &s in &succs[b] {
                    if s < n {
                        for c in 0..128 {
                            out[c] |= live_in[s][c];
                        }
                        sout |= scc_in[s];
                    }
                }
                let mut inp = [false; 128];
                for c in 0..128 {
                    inp[c] = blk_use[b][c] || (out[c] && !blk_def[b][c]);
                }
                let sinp = blk_scc_use[b] || (sout && !blk_scc_def[b]);
                if inp != live_in[b] || out != live_out[b] || sinp != scc_in[b] || sout != scc_out[b]
                {
                    live_in[b] = inp;
                    live_out[b] = out;
                    scc_in[b] = sinp;
                    scc_out[b] = sout;
                    changed = true;
                }
            }
        }
        (live_in, live_out, scc_in, scc_out)
    }

    pub(crate) fn compute_vgpr_liveness(
        &self,
        wave64: bool,
        pixel: bool,
        exec_in: &[super::execflow::ExecState],
        mut extra_block_reads: impl FnMut(usize, &mut [bool; 256]),
    ) -> (Vec<[bool; 256]>, Vec<[bool; 256]>) {
        let n = self.blocks.len();
        let mut live_in = vec![[false; 256]; n];
        let mut live_out = vec![[false; 256]; n];
        if n == 0 {
            return (live_in, live_out);
        }
        if self.uses_dynamic_vgprs {
            live_in.fill([true; 256]);
            live_out.fill([true; 256]);
            return (live_in, live_out);
        }

        let mut blk_use = vec![[false; 256]; n];
        let mut blk_def = vec![[false; 256]; n];
        for (b, blk) in self.blocks.iter().enumerate() {
            let mut u = [false; 256];
            let mut d = [false; 256];
            extra_block_reads(b, &mut u);
            let mut st = exec_in.get(b).cloned();
            for inst in &blk.insts {
                let exec_all = !self.modifies_exec
                    || st.as_ref().is_some_and(|s| s.exec == super::execflow::ALL);
                let name = inst.name().unwrap_or("");
                let fields = inst.fields(wave64);
                let mut r = [false; 256];
                let mut w = [false; 256];
                collect_vgpr_liveness_rw(inst, &fields, name, exec_all, &mut r, &mut w);
                for v in 0..256 {
                    if r[v] && !d[v] {
                        u[v] = true;
                    }
                    if w[v] {
                        d[v] = true;
                    }
                }
                if let Some(s) = st.as_mut() {
                    s.step(inst, wave64, pixel);
                }
            }
            blk_use[b] = u;
            blk_def[b] = d;
        }

        let call_ret_blocks: Vec<usize> = self
            .blocks
            .iter()
            .filter_map(|blk| match blk.term {
                Terminator::Call { ret_block, .. } if ret_block < n => Some(ret_block),
                _ => None,
            })
            .collect();
        let succs: Vec<Vec<usize>> = (0..n)
            .map(|b| match self.blocks[b].term {
                Terminator::IndirectJump { .. } => call_ret_blocks.clone(),
                _ => self.successors(b),
            })
            .collect();

        let mut changed = true;
        while changed {
            changed = false;
            for b in (0..n).rev() {
                let mut out = if matches!(self.blocks[b].term, Terminator::IndirectJump { .. })
                    && call_ret_blocks.is_empty()
                {
                    [true; 256]
                } else {
                    [false; 256]
                };
                for &s in &succs[b] {
                    if s < n {
                        for v in 0..256 {
                            out[v] |= live_in[s][v];
                        }
                    }
                }
                let mut inp = [false; 256];
                for v in 0..256 {
                    inp[v] = blk_use[b][v] || (out[v] && !blk_def[b][v]);
                }
                if inp != live_in[b] || out != live_out[b] {
                    live_in[b] = inp;
                    live_out[b] = out;
                    changed = true;
                }
            }
        }
        (live_in, live_out)
    }

    pub(crate) fn compute_vgpr_inactive_obs(
        &self,
        wave64: bool,
        pixel: bool,
        exec_in: &[super::execflow::ExecState],
        vgpr_live_out: &[[bool; 256]],
        rq: &super::rayquery::Plan,
    ) -> Vec<[u64; 4]> {
        let n = self.blocks.len();
        let mut blk_gen = vec![[0u64; 4]; n];
        let mut blk_kill = vec![[0u64; 4]; n];

        for b in 0..n {
            if rq.by_header.contains_key(&b) {
                let mut s_ignored = [false; 128];
                let mut v_use = [false; 256];
                let mut scc_ignored = false;
                rq.collect_block_reads(b, wave64, &mut s_ignored, &mut v_use, &mut scc_ignored);
                let live_v = vgpr_live_out.get(b).copied().unwrap_or([true; 256]);
                for v in 0..256 {
                    if live_v[v] || v_use[v] {
                        blk_gen[b][v >> 6] |= 1u64 << (v & 63);
                    }
                }
                continue;
            }
            let insts = &self.blocks[b].insts;
            if insts.is_empty() && !rq.is_active() {
                continue;
            }
            let mut exec_all_at = vec![false; insts.len()];
            if let Some(st_in) = exec_in.get(b) {
                let mut st = st_in.clone();
                for (k, inst) in insts.iter().enumerate() {
                    exec_all_at[k] = st.exec == super::execflow::ALL;
                    st.step(inst, wave64, pixel);
                }
            }
            let mut live_v = vgpr_live_out.get(b).copied().unwrap_or([true; 256]);
            let mut obs_gen = [0u64; 4];
            let mut obs_kill = [0u64; 4];
            for k in (0..insts.len()).rev() {
                let inst = &insts[k];
                let name = inst.name().unwrap_or("");
                let fields = inst.fields(wave64);

                let mut sr = [false; 128];
                let mut sw = [false; 128];
                collect_sgpr_rw(&fields, name, &mut sr, &mut sw);
                let exec_written = sw[126]
                    || (wave64 && sw[127])
                    || name.starts_with("v_cmpx_")
                    || name.contains("saveexec")
                    || name.contains("wrexec");
                if exec_written && !super::execflow::is_strict_exec_shrink(&fields, name) {
                    for (v, &lv) in live_v.iter().enumerate() {
                        if lv {
                            let w = v >> 6;
                            let bit = 1u64 << (v & 63);
                            obs_gen[w] |= bit;
                            obs_kill[w] &= !bit;
                        }
                    }
                }

                let mut vr = [false; 256];
                let mut vk = [false; 256];
                collect_vgpr_liveness_rw(inst, &fields, name, true, &mut vr, &mut vk);
                let cross = super::execflow::is_cross_lane_vgpr_read(inst, &fields, name, pixel);

                if exec_all_at[k] {
                    for v in 0..256 {
                        if vk[v] {
                            live_v[v] = false;
                            let w = v >> 6;
                            let bit = 1u64 << (v & 63);
                            obs_gen[w] &= !bit;
                            obs_kill[w] |= bit;
                        }
                    }
                }
                for v in 0..256 {
                    if vr[v] {
                        live_v[v] = true;
                        if cross {
                            let w = v >> 6;
                            let bit = 1u64 << (v & 63);
                            obs_gen[w] |= bit;
                            obs_kill[w] &= !bit;
                        }
                    }
                }
            }
            if rq.is_active() {
                let mut s_ignored = [false; 128];
                let mut v_use = [false; 256];
                let mut scc_ignored = false;
                rq.collect_block_reads(b, wave64, &mut s_ignored, &mut v_use, &mut scc_ignored);
                for (v, &used) in v_use.iter().enumerate() {
                    if used {
                        let w = v >> 6;
                        let bit = 1u64 << (v & 63);
                        obs_gen[w] |= bit;
                        obs_kill[w] &= !bit;
                    }
                }
            }
            blk_gen[b] = obs_gen;
            blk_kill[b] = obs_kill;
        }

        let call_ret_blocks: Vec<usize> = self
            .blocks
            .iter()
            .filter_map(|blk| match blk.term {
                Terminator::Call { ret_block, .. } if ret_block < n => Some(ret_block),
                _ => None,
            })
            .collect();
        let succs: Vec<Vec<usize>> = (0..n)
            .map(|b| match self.blocks[b].term {
                Terminator::IndirectJump { .. } => call_ret_blocks.clone(),
                _ => self.successors(b),
            })
            .collect();

        let mut obs_in = vec![[0u64; 4]; n];
        let mut obs_out = vec![[0u64; 4]; n];
        let mut changed = true;
        while changed {
            changed = false;
            for b in (0..n).rev() {
                let mut out = if matches!(self.blocks[b].term, Terminator::IndirectJump { .. })
                    && call_ret_blocks.is_empty()
                {
                    [u64::MAX; 4]
                } else {
                    [0u64; 4]
                };
                for &s in &succs[b] {
                    if s < n {
                        for w in 0..4 {
                            out[w] |= obs_in[s][w];
                        }
                    }
                }
                let mut inp = [0u64; 4];
                for w in 0..4 {
                    inp[w] = blk_gen[b][w] | (out[w] & !blk_kill[b][w]);
                }
                if inp != obs_in[b] || out != obs_out[b] {
                    obs_in[b] = inp;
                    obs_out[b] = out;
                    changed = true;
                }
            }
        }
        obs_out
    }
}

pub(crate) fn mem_vgpr_span_conserv(name: &str, dwords: u8) -> usize {
    let by_name: usize = if name.contains("cmpswap_x2")
        || name.contains("_b128")
        || name.contains("_dwordx4")
        || name.contains("_xyzw")
        || name.contains("2_b64")
        || name.contains("2st64_b64")
    {
        4
    } else if name.contains("_b96") || name.contains("_dwordx3") || name.contains("_xyz") {
        3
    } else if name.contains("_b64")
        || name.contains("_dwordx2")
        || name.contains("_x2")
        || name.contains("_xy")
        || name.contains("2_b32")
        || name.contains("2st64_b32")
        || name.contains("cmpswap")
    {
        2
    } else {
        1
    };
    usize::from(dwords.max(1)).max(by_name)
}

pub(crate) fn collect_vgpr_liveness_rw(
    inst: &Instruction,
    fields: &Fields,
    name: &str,
    exec_all: bool,
    read: &mut [bool; 256],
    kill: &mut [bool; 256],
) {
    if name.starts_with("v_movrel") || name.starts_with("v_swaprel") || name.starts_with("s_set_gpr_idx") {
        read.fill(true);
        return;
    }
    let mark_range = |arr: &mut [bool; 256], base: u8, count: usize| {
        for k in 0..count {
            let r = usize::from(base) + k;
            if r < 256 {
                arr[r] = true;
            }
        }
    };
    let mark_op = |arr: &mut [bool; 256], op: &Operand, min_n: usize| {
        if let Operand::Vector { reg, dwords } = *op {
            mark_range(arr, reg, usize::from(dwords.max(1)).max(min_n));
        }
    };
    match fields {
        Fields::Valu(v) => {
            for s in &v.src {
                mark_op(read, s, 1);
            }
            if name == "v_swap_b32" {
                if let Some(d) = &v.dst {
                    mark_op(read, d, 1);
                }
                return;
            }
            let partial_16 = name.ends_with("_f16")
                || name.ends_with("_u16")
                || name.ends_with("_i16")
                || name.ends_with("_b16")
                || name.contains("_f16_")
                || name.contains("_u16_")
                || name.contains("_i16_")
                || name.contains("_b16_");
            let is_packed_full32 = name.starts_with("v_pk_")
                || name.starts_with("v_cvt_pk")
                || name.starts_with("v_cvt_f32_")
                || name.starts_with("v_cvt_u32_")
                || name.starts_with("v_cvt_i32_")
                || name.starts_with("v_pack_b32_")
                || name.starts_with("v_dot");
            let reads_dst = v.dpp.is_some()
                || v.sdwa.is_some()
                || name == "v_writelane_b32"
                || name.starts_with("v_fmac_")
                || name.starts_with("v_mac_")
                || name.contains("dot4c")
                || name.contains("dot2c")
                || name.contains("dot8c")
                || (partial_16 && !is_packed_full32);
            if let Some(d) = &v.dst {
                if reads_dst || !exec_all {
                    mark_op(read, d, 1);
                } else {
                    mark_op(kill, d, 1);
                }
            }
        }
        Fields::Vintrp { dst, src, .. } => {
            mark_op(read, src, 1);
            if name.contains("_p2_") || !exec_all {
                mark_op(read, dst, 1);
            } else {
                mark_op(kill, dst, 1);
            }
        }
        Fields::Ds { dst, addr, data, .. } => {
            if let Some(a) = addr {
                mark_op(read, a, 1);
            }
            let span = mem_vgpr_span_conserv(name, 1);
            for d in data {
                mark_op(read, d, span);
            }
            if let Some(d) = dst {
                let dspan = mem_vgpr_span_conserv(name, 1);
                if !exec_all || name.contains("_d16") || !name.starts_with("ds_read") {
                    mark_op(read, d, dspan);
                } else {
                    mark_op(kill, d, dspan);
                }
            }
        }
        Fields::Buffer {
            data,
            addr,
            idxen,
            offen,
            ..
        } => {
            if *idxen || *offen {
                mark_op(read, addr, 1 + usize::from(*idxen && *offen));
            }
            if let Some(d) = data {
                let span = if let Operand::Vector { dwords, .. } = *d {
                    mem_vgpr_span_conserv(name, dwords)
                } else {
                    1
                };
                if name.contains("_store_")
                    || name.contains("_atomic_")
                    || name.contains("_d16")
                    || name.contains("_format_")
                    || !exec_all
                {
                    mark_op(read, d, span);
                } else if name.contains("_load_") {
                    mark_op(kill, d, span);
                } else {
                    mark_op(read, d, span);
                }
            }
        }
        Fields::Flat {
            dst,
            addr,
            data,
            saddr,
            ..
        } => {
            let is_scratch = inst.encoding == Encoding::Scratch || name.starts_with("scratch_");
            if let Some(a) = addr {
                let addr_n = if is_scratch
                    || matches!(saddr, Some(Operand::Scalar { code, .. }) if *code != NULL && *code != 127)
                {
                    1
                } else {
                    2
                };
                mark_op(read, a, addr_n);
            }
            if let Some(d) = data {
                let span = if let Operand::Vector { dwords, .. } = *d {
                    mem_vgpr_span_conserv(name, dwords)
                } else {
                    1
                };
                mark_op(read, d, span);
            }
            if let Some(d) = dst {
                let span = if let Operand::Vector { dwords, .. } = *d {
                    mem_vgpr_span_conserv(name, dwords)
                } else {
                    1
                };
                if !exec_all || name.contains("_d16") || !name.contains("_load_") {
                    mark_op(read, d, span);
                } else {
                    mark_op(kill, d, span);
                }
            }
        }
        Fields::Image {
            data,
            addr,
            rsrc,
            sampler,
            d16,
            ..
        } => {
            for r in super::image::flatten_addr_vgprs(addr) {
                read[usize::from(r)] = true;
            }
            mark_op(read, rsrc, 8);
            if let Some(s) = sampler {
                mark_op(read, s, 4);
            }
            if name.starts_with("image_store")
                || name.starts_with("image_atomic_")
                || !exec_all
                || *d16
            {
                mark_op(read, data, 4);
            }
        }
        Fields::Exp { src, .. } => {
            for s in src.iter().flatten() {
                mark_op(read, s, 1);
            }
        }
        Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } => {}
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tgt {
    Node(usize),
    Break,
    Continue,
    Return,
    ExitTo(u32),
    Exit,
}

struct Reach {
    reach: HashMap<usize, Vec<u64>>,
    topo: HashMap<usize, usize>,
    ipdom: HashMap<usize, Option<usize>>,
    succs: HashMap<usize, Vec<Tgt>>,
    tails: HashSet<usize>,
}

struct LoopInfo {
    body: Vec<bool>,
    parent: Option<usize>,
    exits: Vec<usize>,
}

struct Structurizer<'a> {
    cfg: &'a Cfg,
    loops: HashMap<usize, LoopInfo>,
    innermost: Vec<Option<usize>>,
    budget: std::cell::Cell<usize>,
    direct_returns: bool,
}

impl<'a> Structurizer<'a> {
    fn new(cfg: &'a Cfg) -> Result<Self, &'static str> {
        let n = cfg.blocks.len();
        if cfg
            .blocks
            .iter()
            .any(|b| matches!(b.term, Terminator::Call { .. } | Terminator::IndirectJump { .. }))
        {
            return Err("call or indirect jump");
        }
        let succs: Vec<Vec<usize>> = (0..n).map(|b| cfg.successors(b)).collect();
        let mut post = Vec::with_capacity(n);
        let mut seen = vec![false; n];
        let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
        seen[0] = true;
        while let Some(&mut (b, ref mut i)) = stack.last_mut() {
            if let Some(&s) = succs[b].get(*i) {
                *i += 1;
                if !seen[s] {
                    seen[s] = true;
                    stack.push((s, 0));
                }
            } else {
                post.push(b);
                stack.pop();
            }
        }
        let rpo: Vec<usize> = post.iter().rev().copied().collect();
        let mut order = vec![usize::MAX; n];
        for (i, &b) in rpo.iter().enumerate() {
            order[b] = i;
        }
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for &b in &rpo {
            for &s in &succs[b] {
                preds[s].push(b);
            }
        }
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let intersect = |idom: &[usize], mut a: usize, mut b: usize| {
            while a != b {
                while order[a] > order[b] {
                    a = idom[a];
                }
                while order[b] > order[a] {
                    b = idom[b];
                }
            }
            a
        };
        loop {
            let mut changed = false;
            for &b in rpo.iter().skip(1) {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    new = if new == usize::MAX {
                        p
                    } else {
                        intersect(&idom, p, new)
                    };
                }
                if new != idom[b] {
                    idom[b] = new;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 {
                return false;
            }
            b = idom[b];
        };

        let mut loops: HashMap<usize, LoopInfo> = HashMap::new();
        for &u in &rpo {
            for &h in &succs[u] {
                if order[h] > order[u] {
                    continue;
                }
                if !dominates(h, u) {
                    return Err("irreducible");
                }
                let info = loops.entry(h).or_insert_with(|| LoopInfo {
                    body: vec![false; n],
                    parent: None,
                    exits: Vec::new(),
                });
                info.body[h] = true;
                let mut work = vec![u];
                while let Some(x) = work.pop() {
                    if info.body[x] {
                        continue;
                    }
                    info.body[x] = true;
                    work.extend(preds[x].iter().copied());
                }
            }
        }
        let mut innermost: Vec<Option<usize>> = vec![None; n];
        let mut headers: Vec<usize> = loops.keys().copied().collect();
        headers.sort_by_key(|h| std::cmp::Reverse(loops[h].body.iter().filter(|&&x| x).count()));
        for &h in &headers {
            for b in 0..n {
                if loops[&h].body[b] {
                    innermost[b] = Some(h);
                }
            }
        }
        for &h in &headers {
            let parent = {
                let mut p = None;
                for &o in &headers {
                    if o != h
                        && loops[&o].body[h]
                        && p.is_none_or(|q: usize| {
                            loops[&o].body.iter().filter(|&&x| x).count()
                                < loops[&q].body.iter().filter(|&&x| x).count()
                        })
                    {
                        p = Some(o);
                    }
                }
                p
            };
            let mut exits: Vec<usize> = Vec::new();
            for b in 0..n {
                if !loops[&h].body[b] {
                    continue;
                }
                for &t in &succs[b] {
                    if !loops[&h].body[t] && !exits.contains(&t) {
                        exits.push(t);
                    }
                }
            }
            exits.sort_unstable();
            let info = loops.get_mut(&h).unwrap();
            info.parent = parent;
            info.exits = exits;
        }
        Ok(Self {
            cfg,
            loops,
            innermost,
            budget: std::cell::Cell::new(4 * n + 64),
            direct_returns: false,
        })
    }

    fn map(&self, region: Option<usize>, t: usize) -> Result<Tgt, &'static str> {
        if let Some(h) = region {
            if t == h {
                return Ok(Tgt::Continue);
            }
            let exits = &self.loops[&h].exits;
            if let Some(i) = exits.iter().position(|&e| e == t) {
                return Ok(if exits.len() == 1 {
                    Tgt::Break
                } else {
                    Tgt::ExitTo(i as u32)
                });
            }
        }
        if self.direct_returns
            && matches!(self.cfg.blocks[t].term, Terminator::End)
            && self.cfg.blocks[t].insts.is_empty()
        {
            return Ok(Tgt::Return);
        }
        match self.innermost[t] {
            r if r == region => Ok(Tgt::Node(t)),
            Some(c) if c == t && self.loops[&c].parent == region => Ok(Tgt::Node(t)),
            _ => Err("branch into another region"),
        }
    }

    fn is_loop_node(&self, region: Option<usize>, b: usize) -> bool {
        region != Some(b) && self.loops.get(&b).is_some_and(|l| l.parent == region)
    }

    fn node_succs(&self, region: Option<usize>, b: usize) -> Result<Vec<Tgt>, &'static str> {
        if self.is_loop_node(region, b) {
            let exits = &self.loops[&b].exits;
            if exits.is_empty() {
                return Ok(vec![Tgt::Exit]);
            }
            return exits.iter().map(|&e| self.map(region, e)).collect();
        }
        match self.cfg.blocks[b].term {
            Terminator::End => Ok(vec![Tgt::Return]),
            _ => self
                .cfg
                .successors(b)
                .into_iter()
                .map(|t| self.map(region, t))
                .collect(),
        }
    }

    fn analyze(&self, region: Option<usize>, entry: usize) -> Result<Reach, &'static str> {
        let words = self.cfg.blocks.len().div_ceil(64);
        let mut post: Vec<usize> = Vec::new();
        let mut on_stack: HashSet<usize> = HashSet::from([entry]);
        let mut seen: HashSet<usize> = HashSet::from([entry]);
        let mut stack: Vec<(usize, Vec<Tgt>, usize)> = vec![(entry, self.node_succs(region, entry)?, 0)];
        while let Some(top) = stack.last_mut() {
            let b = top.0;
            if let Some(&t) = top.1.get(top.2) {
                top.2 += 1;
                if let Tgt::Node(s) = t {
                    if on_stack.contains(&s) {
                        return Err("cycle inside a region");
                    }
                    if seen.insert(s) {
                        on_stack.insert(s);
                        let ss = self.node_succs(region, s)?;
                        stack.push((s, ss, 0));
                    }
                }
            } else {
                post.push(b);
                on_stack.remove(&b);
                stack.pop();
            }
        }
        let mut reach: HashMap<usize, Vec<u64>> = HashMap::new();
        let mut topo: HashMap<usize, usize> = HashMap::new();
        let mut ipdom: HashMap<usize, Option<usize>> = HashMap::new();
        let mut depth: HashMap<usize, usize> = HashMap::new();
        let mut succs: HashMap<usize, Vec<Tgt>> = HashMap::new();
        let mut tails: HashSet<usize> = HashSet::new();
        for (i, &b) in post.iter().enumerate() {
            let ss = self.node_succs(region, b)?;
            let mut r = vec![0u64; words];
            r[b / 64] |= 1 << (b % 64);
            let mut acc: Option<Option<usize>> = None;
            for &t in &ss {
                let p = match t {
                    Tgt::Node(x) => {
                        for (w, y) in r.iter_mut().zip(&reach[&x]) {
                            *w |= y;
                        }
                        Some(x)
                    }
                    _ => None,
                };
                acc = Some(match acc {
                    None => p,
                    Some(q) => {
                        let d = |x: Option<usize>| x.map_or(0, |x| depth[&x]);
                        let (mut a, mut c) = (q, p);
                        while a != c {
                            if d(a) >= d(c) {
                                a = a.and_then(|x| ipdom[&x]);
                            } else {
                                c = c.and_then(|x| ipdom[&x]);
                            }
                        }
                        a
                    }
                });
            }
            let id = acc.unwrap_or(None);
            ipdom.insert(b, id);
            depth.insert(b, id.map_or(0, |x| depth[&x]) + 1);
            let tail = !self.is_loop_node(region, b)
                && match self.cfg.blocks[b].term {
                    Terminator::End => true,
                    Terminator::Jump(_) => matches!(ss.as_slice(), [Tgt::Node(x)] if tails.contains(x)),
                    _ => false,
                };
            if tail {
                tails.insert(b);
            }
            reach.insert(b, r);
            topo.insert(b, post.len() - i);
            succs.insert(b, ss);
        }
        Ok(Reach {
            reach,
            topo,
            ipdom,
            succs,
            tails,
        })
    }

    fn merge(&self, info: &Reach, at: usize, targets: &[Tgt], stop: Tgt) -> Option<usize> {
        if let Some(m) = info.ipdom[&at] {
            return Some(m);
        }
        let nodes: Vec<usize> = targets
            .iter()
            .filter_map(|t| match *t {
                Tgt::Node(x) => Some(x),
                _ => None,
            })
            .collect();
        let (&first, rest) = nodes.split_first()?;
        let limit = match stop {
            Tgt::Node(s) => info.topo[&s],
            _ => usize::MAX,
        };
        let bit = |set: &[u64], x: usize| set[x / 64] >> (x % 64) & 1 != 0;
        let mut candidates: Vec<usize> = Vec::new();
        for (w, &x) in info.reach[&first].iter().enumerate() {
            let mut common = rest.iter().fold(x, |acc, r| acc & info.reach[r][w]);
            while common != 0 {
                let c = w * 64 + common.trailing_zeros() as usize;
                common &= common - 1;
                if !info.tails.contains(&c) && info.topo[&c] <= limit {
                    candidates.push(c);
                }
            }
        }
        candidates.sort_by_key(|c| info.topo[c]);
        'next: for c in candidates {
            let after = &info.reach[&c];
            let mut seen: HashSet<usize> = HashSet::new();
            let mut work = nodes.clone();
            while let Some(x) = work.pop() {
                if x == c || info.tails.contains(&x) || !seen.insert(x) {
                    continue;
                }
                if bit(after, x) {
                    continue 'next;
                }
                for t in &info.succs[&x] {
                    if let Tgt::Node(y) = *t {
                        work.push(y);
                    }
                }
            }
            return Some(c);
        }
        None
    }

    fn top(&self) -> Result<Region, &'static str> {
        let info = self.analyze(None, 0)?;
        self.seq(None, &info, Tgt::Node(0), Tgt::Exit)
    }

    fn region(&self, h: usize) -> Result<Region, &'static str> {
        let info = self.analyze(Some(h), h)?;
        self.seq(Some(h), &info, Tgt::Node(h), Tgt::Exit)
    }

    fn seq(
        &self,
        region: Option<usize>,
        info: &Reach,
        mut cur: Tgt,
        stop: Tgt,
    ) -> Result<Region, &'static str> {
        let mut items = Vec::new();
        loop {
            if cur == stop {
                break;
            }
            let b = match cur {
                Tgt::Break => {
                    items.push(Region::Break);
                    break;
                }
                Tgt::Continue => {
                    items.push(Region::Continue);
                    break;
                }
                Tgt::Return => {
                    items.push(Region::Return);
                    break;
                }
                Tgt::ExitTo(i) => {
                    items.push(Region::Exit(i));
                    break;
                }
                Tgt::Exit => break,
                Tgt::Node(b) => b,
            };
            let left = self.budget.get();
            if left == 0 {
                return Err("too much duplication");
            }
            self.budget.set(left - 1);
            if self.is_loop_node(region, b) {
                items.push(Region::Loop(Box::new(self.region(b)?)));
                let targets = self.node_succs(region, b)?;
                match targets.as_slice() {
                    [Tgt::Exit] => break,
                    [one] => cur = *one,
                    _ => {
                        let joined = self.merge(info, b, &targets, stop);
                        let merge = joined.map_or(stop, Tgt::Node);
                        let arms = targets
                            .iter()
                            .map(|&t| self.seq(region, info, t, merge))
                            .collect::<Result<Vec<_>, _>>()?;
                        items.push(Region::Dispatch(arms));
                        if joined.is_none() {
                            break;
                        }
                        cur = merge;
                    }
                }
                continue;
            }
            match self.cfg.blocks[b].term {
                Terminator::End => {
                    items.push(Region::End(b));
                    break;
                }
                Terminator::Jump(t) => {
                    items.push(Region::Block(b));
                    cur = self.map(region, t)?;
                }
                Terminator::Branch {
                    cond_op,
                    taken,
                    not_taken,
                } => {
                    if taken == not_taken {
                        items.push(Region::Block(b));
                        cur = self.map(region, taken)?;
                        continue;
                    }
                    let then_t = self.map(region, taken)?;
                    let else_t = self.map(region, not_taken)?;
                    let joined = self.merge(info, b, &[then_t, else_t], stop);
                    let merge = joined.map_or(stop, Tgt::Node);
                    let then_body = self.seq(region, info, then_t, merge)?;
                    let else_body = if else_t == merge {
                        None
                    } else {
                        Some(Box::new(self.seq(region, info, else_t, merge)?))
                    };
                    items.push(Region::If {
                        header: b,
                        cond_op,
                        then_body: Box::new(then_body),
                        else_body,
                    });
                    if joined.is_none() {
                        break;
                    }
                    cur = merge;
                }
                Terminator::Call { .. } | Terminator::IndirectJump { .. } => {
                    return Err("call or indirect jump");
                }
            }
        }
        Ok(if items.len() == 1 {
            items.pop().unwrap()
        } else {
            Region::Seq(items)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::asm::{Arg, Mods, assemble, program};

    fn decode_one(words: &[u32]) -> Instruction {
        let bytes = program(&[words.to_vec()]);
        let insts = gfx10::decode(&bytes).unwrap();
        assert_eq!(insts.len(), 2);
        insts.into_iter().next().unwrap()
    }

    #[test]
    fn collect_liveness_rw_tracks_scc_exec_and_vcc() {
        let cmp = decode_one(&assemble("s_cmp_eq_u32", None, &[Arg::S(2), Arg::S(3)], Mods::default()).unwrap());
        let mut r = [false; 128];
        let mut w = [false; 128];
        let (sr, sw) = collect_liveness_rw(&cmp, &cmp.fields(false), cmp.name().unwrap(), false, &mut r, &mut w);
        assert!(r[2] && r[3]);
        assert!(!sr && sw);

        let csel = decode_one(
            &assemble("s_cselect_b32", Some(Arg::S(4)), &[Arg::S(2), Arg::S(3)], Mods::default()).unwrap(),
        );
        let mut r = [false; 128];
        let mut w = [false; 128];
        let (sr, sw) = collect_liveness_rw(&csel, &csel.fields(false), csel.name().unwrap(), false, &mut r, &mut w);
        assert!(r[2] && r[3] && w[4]);
        assert!(sr && !sw);

        let vmov = decode_one(&assemble("v_mov_b32", Some(Arg::V(1)), &[Arg::V(0)], Mods::default()).unwrap());
        let mut r32 = [false; 128];
        let mut w32 = [false; 128];
        collect_liveness_rw(&vmov, &vmov.fields(false), vmov.name().unwrap(), false, &mut r32, &mut w32);
        assert!(r32[126] && !r32[127]);

        let mut r64 = [false; 128];
        let mut w64 = [false; 128];
        collect_liveness_rw(&vmov, &vmov.fields(true), vmov.name().unwrap(), true, &mut r64, &mut w64);
        assert!(r64[126] && r64[127]);

        let vadd_co = decode_one(
            &assemble("v_add_co_ci_u32", Some(Arg::V(2)), &[Arg::V(0), Arg::V(1)], Mods::default()).unwrap(),
        );
        let mut r = [false; 128];
        let mut w = [false; 128];
        collect_liveness_rw(
            &vadd_co,
            &vadd_co.fields(false),
            vadd_co.name().unwrap(),
            false,
            &mut r,
            &mut w,
        );
        assert!(w[106]);
        let mut r64 = [false; 128];
        let mut w64 = [false; 128];
        collect_liveness_rw(
            &vadd_co,
            &vadd_co.fields(true),
            vadd_co.name().unwrap(),
            true,
            &mut r64,
            &mut w64,
        );
        assert!(w64[106] && w64[107]);
    }

    #[test]
    fn collect_vgpr_liveness_rw_respects_exec_all_and_rmw() {
        let vmov = decode_one(&assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::V(1)], Mods::default()).unwrap());
        let mut r = [false; 256];
        let mut k = [false; 256];
        collect_vgpr_liveness_rw(&vmov, &vmov.fields(false), vmov.name().unwrap(), true, &mut r, &mut k);
        assert!(r[1] && !r[2] && k[2]);

        let mut r = [false; 256];
        let mut k = [false; 256];
        collect_vgpr_liveness_rw(&vmov, &vmov.fields(false), vmov.name().unwrap(), false, &mut r, &mut k);
        assert!(r[1] && r[2] && !k[2]);

        let vfmac = decode_one(
            &assemble("v_fmac_f32", Some(Arg::V(2)), &[Arg::V(0), Arg::V(1)], Mods::default()).unwrap(),
        );
        let mut r = [false; 256];
        let mut k = [false; 256];
        collect_vgpr_liveness_rw(&vfmac, &vfmac.fields(false), vfmac.name().unwrap(), true, &mut r, &mut k);
        assert!(r[0] && r[1] && r[2] && !k[2]);
    }

    #[test]
    fn a_register_one_merged_program_writes_stays_live_from_the_start_for_the_other() {
        // Arrange: the first program writes v3 before reading it; the second reads the v3 it started with.
        let xor = assemble("v_xor_b32", Some(Arg::V(3)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap();
        let add = assemble("v_add_f32", Some(Arg::V(4)), &[Arg::V(3), Arg::V(1)], Mods::default()).unwrap();
        let merged = crate::merge::merge(&[&program(&[xor.clone(), add.clone()]), &program(&[add])]).unwrap();
        let mut cfg = Cfg::build(&merged.code, false, 0).unwrap();

        // Act
        cfg.guard_variants(&merged.variants).unwrap();
        let exec_in = super::super::execflow::analyze(&cfg, false, false, false, &super::super::rayquery::Plan::default());
        let (v_in, _) = cfg.compute_vgpr_liveness(false, false, &exec_in, |_, _| {});

        // Assert
        let guarded = cfg.blocks.iter().position(|b| b.insts.first().is_some_and(|i| i.name() == Some("v_xor_b32"))).unwrap();
        let entry = cfg.blocks.iter().position(|b| matches!(b.term, Terminator::Branch { taken, .. } if taken == guarded)).unwrap();
        assert!(matches!(cfg.blocks[entry].term, Terminator::Branch { cond_op, .. } if variant_of(cond_op) == Some(1)));
        assert!(v_in[0][3], "v3 is live at the start: the second program never writes it");
    }

    #[test]
    fn a_user_sgpr_one_merged_program_overwrites_is_still_loaded_for_the_other() {
        // Arrange: the first program overwrites s0 before reading it; the second reads the s0 it started with.
        let set = assemble("s_mov_b32", Some(Arg::S(0)), &[Arg::S(5)], Mods::default()).unwrap();
        let read = assemble("v_mov_b32", Some(Arg::V(1)), &[Arg::S(0)], Mods::default()).unwrap();
        let merged = crate::merge::merge(&[&program(&[set, read.clone()]), &program(&[read])]).unwrap();
        let mut cfg = Cfg::build(&merged.code, false, 0).unwrap();

        // Act
        cfg.guard_variants(&merged.variants).unwrap();

        // Assert
        assert!(cfg.live_in_sgprs[0], "the second program would read 0 in s0");
        assert!(cfg.live_in_sgprs[5]);
    }

    #[test]
    fn skipping_a_run_that_ends_a_block_still_reaches_the_blocks_end() {
        // Arrange: the first program's own instruction is its last before the end.
        let add = assemble("v_add_f32", Some(Arg::V(4)), &[Arg::V(3), Arg::V(1)], Mods::default()).unwrap();
        let xor = assemble("v_xor_b32", Some(Arg::V(3)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap();
        let merged = crate::merge::merge(&[&program(&[add.clone(), xor]), &program(&[add])]).unwrap();
        let mut cfg = Cfg::build(&merged.code, false, 0).unwrap();

        // Act
        cfg.guard_variants(&merged.variants).unwrap();

        // Assert
        let n = cfg.blocks.len();
        let guard = cfg.blocks.iter().position(|b| matches!(b.term, Terminator::Branch { cond_op, .. } if variant_of(cond_op).is_some())).unwrap();
        let Terminator::Branch { taken, not_taken, .. } = cfg.blocks[guard].term else { unreachable!() };
        assert!(taken < n && not_taken < n, "the guard's edges stay in the program");
        assert_eq!(cfg.successors(taken), vec![not_taken], "the run and its skip meet again");
        assert!(matches!(cfg.blocks[not_taken].term, Terminator::End), "where they meet, the program ends");
    }

    #[test]
    fn compute_sgpr_and_vgpr_liveness_propagates_and_honors_extra_reads() {
        let cbranch_scc0_plus_2 = 0xBF84_0002u32;
        let bytes = program(&[
            assemble("s_cmp_eq_u32", None, &[Arg::S(0), Arg::S(1)], Mods::default()).unwrap(),
            vec![cbranch_scc0_plus_2],
            assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::V(2)], Mods::default()).unwrap(),
            assemble("s_mov_b32", Some(Arg::S(4)), &[Arg::S(5)], Mods::default()).unwrap(),
            assemble("v_add_f32", Some(Arg::V(4)), &[Arg::V(3), Arg::V(0)], Mods::default()).unwrap(),
        ]);
        let cfg = Cfg::build(&bytes, false, 0).unwrap();
        assert_eq!(cfg.blocks.len(), 3);

        let (s_in, s_out, scc_in, _scc_out) = cfg.compute_sgpr_liveness(false, |_, _, _| {});
        assert!(s_in[0][0] && s_in[0][1]);
        assert!(s_in[1][5] && s_out[0][5] && s_in[0][5]);
        assert!(!scc_in[0]);

        let (s_in_extra, s_out_extra, _, scc_out_extra) = cfg.compute_sgpr_liveness(false, |b, u, su| {
            if b == 2 {
                u[10] = true;
                *su = true;
            }
        });
        assert!(s_in_extra[2][10] && s_out_extra[1][10] && s_out_extra[0][10] && s_in_extra[0][10]);
        assert!(scc_out_extra[0] && scc_out_extra[1]);

        let exec_in =
            super::super::execflow::analyze(&cfg, false, false, false, &super::super::rayquery::Plan::default());
        let (v_in, v_out) = cfg.compute_vgpr_liveness(false, false, &exec_in, |b, u| {
            if b == 2 {
                u[12] = true;
            }
        });
        assert!(v_in[2][3] && v_in[2][0] && v_in[2][12]);
        assert!(v_out[1][3] && !v_in[1][3]);
        assert!(v_in[1][2]);
        assert!(v_in[0][3] && v_in[0][0] && v_in[0][2] && v_in[0][12]);
    }
}
