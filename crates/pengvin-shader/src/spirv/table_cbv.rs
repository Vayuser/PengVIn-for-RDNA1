use std::collections::{HashMap, HashSet};

use crate::gfx10::{Fields, Instruction, NULL, Operand};
use crate::native::{ResourceType, RootType, UsedResource};

use super::cfg::{Cfg, Terminator};
use super::{ShaderOptions, ShaderStage};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tag {
    User(u8),
    Zero,
    Cbv { slot: u16, word: u8 },
    Unknown,
}

#[derive(Default)]
pub(crate) struct TableCbvPlan {
    pub slot_count: usize,
    pub desc_loads: HashMap<usize, usize>,
    pub buffer_loads: HashMap<usize, usize>,
}

fn kill_operand(st: &mut [Tag; 106], op: &Operand) {
    if let Operand::Scalar { code, dwords } = *op {
        for k in 0..dwords {
            let r = usize::from(code.saturating_add(k));
            if r < st.len() {
                st[r] = Tag::Unknown;
            }
        }
    }
}

fn step(
    st: &mut [Tag; 106],
    inst: &Instruction,
    wave64: bool,
    table_slots: &HashMap<(u8, u32), u16>,
    desc_loads: Option<&mut HashMap<usize, u16>>,
) {
    let name = inst.name().unwrap_or("");
    let fields = inst.fields(wave64);

    if name == "s_mov_b32"
        && let Fields::Sop {
            dst: Some(Operand::Scalar { code: d, dwords: 1 }),
            src,
            ..
        } = &fields
        && let Some(s) = src.first()
    {
        if usize::from(*d) < st.len() {
            st[usize::from(*d)] = match *s {
                Operand::Const(128) | Operand::Literal(0) => Tag::Zero,
                Operand::Scalar { code, .. } if usize::from(code) < st.len() => {
                    st[usize::from(code)]
                }
                _ => Tag::Unknown,
            };
        }
        return;
    }

    if name == "s_mov_b64"
        && let Fields::Sop {
            dst: Some(Operand::Scalar { code: d, dwords: 2 }),
            src,
            ..
        } = &fields
        && let Some(s) = src.first()
    {
        let d = usize::from(*d);
        if d + 1 < st.len() {
            match *s {
                Operand::Const(128) | Operand::Literal(0) => {
                    st[d] = Tag::Zero;
                    st[d + 1] = Tag::Zero;
                }
                Operand::Scalar { code, .. } if usize::from(code) + 1 < st.len() => {
                    let s = usize::from(code);
                    let pair = (st[s], st[s + 1]);
                    st[d] = pair.0;
                    st[d + 1] = pair.1;
                }
                _ => {
                    st[d] = Tag::Unknown;
                    st[d + 1] = Tag::Unknown;
                }
            }
        }
        return;
    }

    // M0-relative scalar writes can clobber any SGPR.
    if name.starts_with("s_movreld_") {
        st.fill(Tag::Unknown);
        return;
    }

    if name == "s_load_dwordx4"
        && let Fields::Smem {
            data: Some(Operand::Scalar { code: d, dwords: 4 }),
            base: Operand::Scalar { code: b, .. },
            offset,
            soffset,
            ..
        } = &fields
    {
        let zero_soff = matches!(
            soffset,
            Operand::Scalar { code: NULL, .. } | Operand::Const(128)
        );
        let b = usize::from(*b);
        let d = usize::from(*d);
        if zero_soff
            && *offset >= 0
            && (*offset as u32).is_multiple_of(4)
            && b + 1 < st.len()
            && d + 3 < st.len()
            && let (Tag::User(ud), Tag::Zero) = (st[b], st[b + 1])
            && let Some(&slot) = table_slots.get(&(ud, (*offset as u32) / 4))
        {
            for k in 0..4u8 {
                st[d + usize::from(k)] = Tag::Cbv { slot, word: k };
            }
            if let Some(loads) = desc_loads {
                loads.insert(inst.offset, slot);
            }
            return;
        }
    }

    match &fields {
        Fields::Sop { dst: Some(op), .. } => kill_operand(st, op),
        Fields::Smem { data: Some(op), .. }
            if !name.starts_with("s_store_") && !name.starts_with("s_buffer_store_") =>
        {
            kill_operand(st, op);
        }
        Fields::Valu(v) => {
            if let Some(op) = &v.dst {
                kill_operand(st, op);
            }
            if let Some(op) = &v.carry {
                kill_operand(st, op);
            }
        }
        Fields::Flat { dst: Some(op), .. } => kill_operand(st, op),
        _ => {}
    }
}

fn proven_cbv_slot(st: &[Tag; 106], rsrc: u8) -> Option<u16> {
    let r = usize::from(rsrc);
    if r + 3 >= st.len() {
        return None;
    }
    let Tag::Cbv { slot, word: 0 } = st[r] else {
        return None;
    };
    for k in 1..4u8 {
        if st[r + usize::from(k)] != (Tag::Cbv { slot, word: k }) {
            return None;
        }
    }
    Some(slot)
}

pub(crate) fn analyze(cfg: &Cfg, opts: &ShaderOptions, first_user_sgpr: u8) -> TableCbvPlan {
    if opts.table_cbvs.is_empty()
        || opts.card_check.is_some()
        || cfg.blocks.is_empty()
    {
        return TableCbvPlan::default();
    }

    let mut table_slots: HashMap<(u8, u32), u16> = HashMap::new();
    for u in opts.table_cbvs.iter() {
        if u.kind == ResourceType::Cbv && u.root == RootType::Table && u.dwords == 4 {
            let next = table_slots.len();
            if let Ok(slot) = u16::try_from(next) {
                table_slots
                    .entry((u.user_data, u.table_offset_dwords))
                    .or_insert(slot);
            }
        }
    }
    if table_slots.is_empty() {
        return TableCbvPlan::default();
    }

    let user_cnt = if matches!(
        opts.stage,
        ShaderStage::Compute | ShaderStage::Amplification
    ) && opts.compute_rsrc2 != 0
    {
        ((opts.compute_rsrc2 >> 1) & 0x1F) as u8
    } else {
        opts.user_sgpr_count
    };
    let count = u32::from(user_cnt).min(64u32.saturating_sub(opts.user_sgpr_base)) as u8;

    let mut entry = [Tag::Unknown; 106];
    for s in 0..count {
        let reg = first_user_sgpr.saturating_add(s);
        if opts.stage == ShaderStage::Amplification
            && !matches!(super::task::amplification_user(reg), super::task::User::Push(d) if d == u32::from(s))
        {
            continue;
        }
        if super::task::mesh_payload_dword(opts, s) {
            continue;
        }
        if usize::from(reg) < entry.len() {
            entry[usize::from(reg)] = Tag::User(s);
        }
    }

    let n = cfg.blocks.len();
    let mut ins: Vec<Option<[Tag; 106]>> = vec![None; n];
    ins[0] = Some(entry);
    let mut work = vec![0usize];
    let mut raw_desc_loads: HashMap<usize, u16> = HashMap::new();

    while let Some(b) = work.pop() {
        let Some(mut st) = ins[b] else {
            continue;
        };
        for inst in &cfg.blocks[b].insts {
            step(&mut st, inst, opts.wave64, &table_slots, None);
        }
        if matches!(
            cfg.blocks[b].term,
            Terminator::Call { .. } | Terminator::IndirectJump { .. }
        ) {
            st = [Tag::Unknown; 106];
        }
        for succ in cfg.successors(b) {
            let changed = match &mut ins[succ] {
                Some(cur) => {
                    let mut ch = false;
                    for (a, &x) in cur.iter_mut().zip(&st) {
                        if *a != x && *a != Tag::Unknown {
                            *a = Tag::Unknown;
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
                work.push(succ);
            }
        }
    }

    let mut raw_buffer_loads: HashMap<usize, u16> = HashMap::new();
    let mut active_raw: HashSet<u16> = HashSet::new();
    for (b, blk) in cfg.blocks.iter().enumerate() {
        let Some(mut st) = ins[b] else {
            continue;
        };
        for inst in &blk.insts {
            let name = inst.name().unwrap_or("");
            if name.starts_with("s_buffer_load_dword")
                && let Fields::Smem {
                    data: Some(Operand::Scalar { dwords, .. }),
                    base: Operand::Scalar { code: rsrc, .. },
                    offset,
                    soffset,
                    ..
                } = inst.fields(opts.wave64)
            {
                let zero_soff = matches!(
                    soffset,
                    Operand::Scalar { code: NULL, .. } | Operand::Const(128)
                );
                if zero_soff
                    && offset >= 0
                    && ((offset as u32) & !3)
                        .checked_add(4 * u32::from(dwords))
                        .is_some()
                    && let Some(slot) = proven_cbv_slot(&st, rsrc)
                {
                    raw_buffer_loads.insert(inst.offset, slot);
                    active_raw.insert(slot);
                }
            }
            step(
                &mut st,
                inst,
                opts.wave64,
                &table_slots,
                Some(&mut raw_desc_loads),
            );
        }
    }

    if active_raw.is_empty() {
        return TableCbvPlan::default();
    }

    let mut sorted: Vec<u16> = active_raw.into_iter().collect();
    sorted.sort_unstable();
    let remap: HashMap<u16, usize> = sorted
        .into_iter()
        .enumerate()
        .map(|(i, raw)| (raw, i))
        .collect();

    let desc_loads = raw_desc_loads
        .into_iter()
        .filter_map(|(off, raw)| remap.get(&raw).map(|&idx| (off, idx)))
        .collect();
    let buffer_loads = raw_buffer_loads
        .into_iter()
        .filter_map(|(off, raw)| remap.get(&raw).map(|&idx| (off, idx)))
        .collect();

    TableCbvPlan {
        slot_count: remap.len(),
        desc_loads,
        buffer_loads,
    }
}

pub fn table_cbv_resources(used: &[UsedResource]) -> Vec<UsedResource> {
    used.iter()
        .copied()
        .filter(|u| u.kind == ResourceType::Cbv && u.root == RootType::Table && u.dwords == 4)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spirv::tests::{count_op, words_to_bytes};
    use crate::spirv::{HashedTableCbvs, HostGfx, Target, translate_gfx10_to_spirv};

    fn cbv(user_data: u8, table_offset_dwords: u32) -> UsedResource {
        UsedResource {
            kind: ResourceType::Cbv,
            root: RootType::Table,
            table_offset_dwords,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data,
            slot: 0,
        }
    }

    // s_mov_b32 sdst, ssrc0 (SOP1 opcode 0x03)
    fn s_mov_b32(sdst: u8, ssrc0: u8) -> u32 {
        0xBE80_0000 | ((u32::from(sdst) & 0x7f) << 16) | (0x03 << 8) | u32::from(ssrc0)
    }

    // s_movreld_b32 sdst, ssrc0 (SOP1 opcode 0x30)
    fn s_movreld_b32(sdst: u8, ssrc0: u8) -> u32 {
        0xBE80_0000 | ((u32::from(sdst) & 0x7f) << 16) | (0x30 << 8) | u32::from(ssrc0)
    }

    // s_load_dwordx4 s[sdata:sdata+3], s[sbase:sbase+1], offset (SMEM op 0x02, soffset=null=125)
    fn s_load_dwordx4(sdata: u8, sbase: u8, offset: u32) -> [u32; 2] {
        let w0 = 0xF408_0000 | ((u32::from(sdata) & 0x7f) << 6) | ((u32::from(sbase) >> 1) & 0x3f);
        let w1 = (u32::from(NULL) << 25) | (offset & 0x001F_FFFF);
        [w0, w1]
    }

    // s_buffer_load_dwordx4 s[sdata:sdata+3], s[sbase:sbase+3], offset (SMEM op 0x0a, soffset=null)
    fn s_buffer_load_dwordx4(sdata: u8, sbase: u8, offset: u32) -> [u32; 2] {
        let w0 = 0xF428_0000 | ((u32::from(sdata) & 0x7f) << 6) | ((u32::from(sbase) >> 1) & 0x3f);
        let w1 = (u32::from(NULL) << 25) | (offset & 0x001F_FFFF);
        [w0, w1]
    }

    // s_buffer_load_dwordx4 with register soffset
    fn s_buffer_load_dwordx4_reg(sdata: u8, sbase: u8, soff: u8, offset: u32) -> [u32; 2] {
        let w0 = 0xF428_0000 | ((u32::from(sdata) & 0x7f) << 6) | ((u32::from(sbase) >> 1) & 0x3f);
        let w1 = (u32::from(soff) << 25) | (offset & 0x001F_FFFF);
        [w0, w1]
    }

    const S_ENDPGM: u32 = 0xBF81_0000;

    #[test]
    fn proven_table_cbv_reduces_per_load_work_and_validates() {
        let [l0, l1] = s_load_dwordx4(12, 8, 0xca0);
        let [b0, b1] = s_buffer_load_dwordx4(20, 12, 0x100);
        let [b2, b3] = s_buffer_load_dwordx4(24, 12, 0x200);
        let [r0, r1] = s_buffer_load_dwordx4_reg(28, 12, 6, 0x0);
        let code = words_to_bytes(&[
            s_mov_b32(8, 4),
            s_mov_b32(9, 128),
            l0,
            l1,
            0xBF06_8006, // s_cmp_eq_u32 s6, 0
            0xBF85_0002, // s_cbranch_scc1 +2 (skip b0..b1)
            b0,
            b1,
            0xBF06_8007, // s_cmp_eq_u32 s7, 0
            0xBF85_0002, // s_cbranch_scc1 +2 (skip b2..b3)
            b2,
            b3,
            r0,
            r1, // dynamic soffset: must stay on general path
            S_ENDPGM,
        ]);

        let cfg = crate::spirv::cfg::Cfg::build(&code, false, 0).unwrap();
        let mut opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            user_sgpr_count: 8,
            full_buffers: true,
            table_cbvs: HashedTableCbvs(vec![cbv(4, 0xca0 / 4)]),
            ..ShaderOptions::default()
        };
        let plan = analyze(&cfg, &opts, 0);
        assert_eq!(plan.slot_count, 1);
        assert_eq!(plan.desc_loads.len(), 1);
        assert_eq!(
            plan.buffer_loads.len(),
            2,
            "only the two immediate-offset CBV loads match"
        );

        // Software path (`full_buffers: true`): V# decode (OpUMulExtended) happens once for the CBV
        // plus once for the dynamic load (2 total), instead of once per s_buffer_load (3 total).
        let with_cbv = translate_gfx10_to_spirv(&code, &opts).unwrap();
        opts.table_cbvs.clear();
        let baseline = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert!(!with_cbv.uses_raw_desc);
        assert_eq!(
            count_op(&baseline.words, super::super::ops::OP_U_MUL_EXTENDED),
            3
        );
        assert_eq!(
            count_op(&with_cbv.words, super::super::ops::OP_U_MUL_EXTENDED),
            2
        );

        // Native RADV.raw_desc path (GFX10.3 & GFX12): builds the raw V# once at s_load_dwordx4 and
        // reuses it across both proven s_buffer_load_dwordx4 loads; the title's V# goes to the card undecoded.
        for host_gfx in [HostGfx::Gfx10_3, HostGfx::Gfx12] {
            let mut native_opts = ShaderOptions {
                stage: ShaderStage::Compute,
                wave64: false,
                user_sgpr_count: 8,
                target: Target { gfx: host_gfx, ..Target::default() },
                table_cbvs: HashedTableCbvs(vec![cbv(4, 0xca0 / 4)]),
                ..ShaderOptions::default()
            };
            let native_cbv = translate_gfx10_to_spirv(&code, &native_opts).unwrap();
            native_opts.table_cbvs.clear();
            let native_base = translate_gfx10_to_spirv(&code, &native_opts).unwrap();
            assert!(native_cbv.uses_raw_desc);
            assert_eq!(count_op(&native_base.words, super::super::ops::OP_U_MUL_EXTENDED), 0);
            assert_eq!(count_op(&native_cbv.words, super::super::ops::OP_U_MUL_EXTENDED), 0);
            assert!(
                native_cbv.words.len() < native_base.words.len(),
                "native table CBV SPIR-V on {host_gfx:?} should be smaller ({} vs {})",
                native_cbv.words.len(),
                native_base.words.len()
            );
        }

        let vopts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            user_sgpr_count: 8,
            table_cbvs: HashedTableCbvs(vec![cbv(4, 0xca0 / 4)]),
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        };
        let prod = translate_gfx10_to_spirv(&code, &vopts).unwrap();
        crate::spirv::tests::assert_spirv_valid(&prod.as_bytes());
    }

    #[test]
    fn direct_and_relative_writes_invalidate_a_tracked_cbv() {
        let [l0, l1] = s_load_dwordx4(12, 8, 0xca0);
        let [b0, b1] = s_buffer_load_dwordx4(20, 12, 0x100);
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            user_sgpr_count: 8,
            table_cbvs: HashedTableCbvs(vec![cbv(4, 0xca0 / 4)]),
            ..ShaderOptions::default()
        };
        for write in [s_mov_b32(14, 128), s_movreld_b32(0, 128)] {
            let code = words_to_bytes(&[
                s_mov_b32(8, 4), s_mov_b32(9, 128), l0, l1, write, b0, b1, S_ENDPGM,
            ]);
            let cfg = crate::spirv::cfg::Cfg::build(&code, false, 0).unwrap();
            let plan = analyze(&cfg, &opts, 0);
            assert!(plan.buffer_loads.is_empty(), "write {write:#x}");
            assert_eq!(plan.slot_count, 0, "write {write:#x}");
        }
    }

    /// Programs whose table CBVs differ only in their register merge as one (the grouping key
    /// leaves `lower_bound` out), so it must not change what they translate to.
    #[test]
    fn a_table_cbvs_register_does_not_change_its_translation() {
        // Arrange: two proven table CBVs, each read once.
        let [l0, l1] = s_load_dwordx4(12, 8, 0xca0);
        let [b0, b1] = s_buffer_load_dwordx4(20, 12, 0x100);
        let [l2, l3] = s_load_dwordx4(16, 8, 0xcb0);
        let [b2, b3] = s_buffer_load_dwordx4(24, 16, 0x200);
        let code = words_to_bytes(&[
            s_mov_b32(8, 4),
            s_mov_b32(9, 128),
            l0,
            l1,
            b0,
            b1,
            l2,
            l3,
            b2,
            b3,
            S_ENDPGM,
        ]);
        let registers = |a: u32, b: u32| {
            let mut first = cbv(4, 0xca0 / 4);
            first.lower_bound = a;
            let mut second = cbv(4, 0xcb0 / 4);
            second.lower_bound = b;
            HashedTableCbvs(vec![first, second])
        };
        let targets = [
            Target::default(),
            Target { gfx: HostGfx::Gfx10_3, ..Target::default() },
            Target { nvidia_shapes: true, ..Target::default() },
        ];
        for target in targets {
            let opts = |table_cbvs| ShaderOptions {
                stage: ShaderStage::Compute,
                wave64: false,
                user_sgpr_count: 8,
                target,
                table_cbvs,
                ..ShaderOptions::default()
            };
            let plan = analyze(&crate::spirv::cfg::Cfg::build(&code, false, 0).unwrap(), &opts(registers(0, 1)), 0);
            assert_eq!(plan.slot_count, 2, "both CBVs take the table CBV path");

            // Act
            let base = translate_gfx10_to_spirv(&code, &opts(registers(0, 1))).unwrap();
            let others: Vec<_> = [(5, 6), (1432, 192), (208, 0)]
                .into_iter()
                .map(|(a, b)| ((a, b), translate_gfx10_to_spirv(&code, &opts(registers(a, b))).unwrap()))
                .collect();

            // Assert
            for ((a, b), other) in others {
                assert_eq!(other.words, base.words, "registers {a}, {b} on {target:?}");
            }
        }
    }

    #[test]
    fn non_cbv_used_resources_are_filtered_out() {
        let srv = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 64,
            lower_bound: 12,
            stride: 2044,
            dwords: 4,
            user_data: 4,
            slot: 0,
        };
        let filtered = table_cbv_resources(&[srv, cbv(4, 808)]);
        assert_eq!(filtered, vec![cbv(4, 808)]);
    }
}
