use super::cfg::{Cfg, Region, Terminator, collect_liveness_rw, inst_writes_scc};
use super::lower::inst_writes_any_vgpr;
use super::task::ExportGuard;
use super::{MeshTopology, ShaderOptions};
use crate::gfx10::{Encoding, Fields, Instruction, Operand, Valu};

const LANE: Operand = Operand::Vector { reg: 0, dwords: 1 };
const SAVED: Operand = Operand::Scalar { code: 8, dwords: 2 };
const EXEC: Operand = Operand::Scalar {
    code: 126,
    dwords: 2,
};
const ZERO: Operand = Operand::Const(128);
const ONE: Operand = Operand::Const(129);
const ALL: Operand = Operand::Const(193);

fn sg(code: u8) -> Operand {
    Operand::Scalar { code, dwords: 1 }
}

pub(super) fn plain(v: &Valu) -> bool {
    v.dpp.is_none()
        && v.sdwa.is_none()
        && v.carry.is_none()
        && v.neg == 0
        && v.abs == 0
        && v.opsel == 0
        && !v.clamp
        && v.omod == 0
}

fn result(i: &Instruction, op: &str, args: &[Operand]) -> Option<Operand> {
    if i.name()? != op {
        return None;
    }
    match i.fields(true) {
        Fields::Sop { dst, src, .. } if src == args => dst,
        Fields::Valu(v) if v.src == args && plain(&v) => v.dst,
        _ => None,
    }
}

fn vector(i: &Instruction, op: &str, args: &[Operand]) -> Option<Operand> {
    let v = result(i, op, args)?;
    matches!(
        v,
        Operand::Vector {
            reg: 1..,
            dwords: 1
        }
    )
    .then_some(v)
}

fn side<'a>(
    cfg: &'a Cfg,
    r: &Region,
    mask: Operand,
    head: usize,
    body: usize,
) -> Option<[&'a [Instruction]; 3]> {
    if mask == ONE {
        let Region::Block(id) = r else { return None };
        let (start, rest) = cfg.blocks[*id].insts.split_at_checked(head)?;
        let (middle, end) = rest.split_at_checked(body)?;
        return Some([start, middle, end]);
    }
    let Region::Seq(steps) = r else { return None };
    let [
        Region::If {
            header,
            cond_op: "s_cbranch_execz",
            then_body,
            else_body: Some(body),
        },
        Region::Block(tail),
    ] = steps.as_slice()
    else {
        return None;
    };
    if !matches!(**then_body, Region::Seq(ref s) if s.is_empty()) {
        return None;
    }
    let Region::Block(id) = **body else {
        return None;
    };
    Some([
        &cfg.blocks[*header].insts,
        &cfg.blocks[id].insts,
        &cfg.blocks[*tail].insts,
    ])
}

fn store(i: &Instruction, base: Operand, value: Operand, offset: u8) -> bool {
    i.name() == Some("ds_write_b32")
        && matches!(i.fields(true), Fields::Ds {
            addr: Some(a), data, offset0, offset1: 0, gds: false, ..
        } if a == base && data == [value] && offset0 == offset)
}

fn load(i: &Instruction, base: Operand, offset: u8) -> Option<Operand> {
    match i.fields(true) {
        Fields::Ds {
            addr: Some(a),
            dst: Some(d @ Operand::Vector { reg: 1.., .. }),
            offset0,
            offset1: 0,
            gds: false,
            ..
        } if i.name()? == "ds_read_b32" && a == base && offset0 == offset => Some(d),
        _ => None,
    }
}

struct Exchange {
    wave: Operand,
    header: usize,
    temps: [Operand; 6],
}

fn exchange(cfg: &Cfg, part: &Region, mask: Operand, v: Operand, p: Operand) -> Option<Exchange> {
    let Region::If {
        header,
        cond_op: "s_cbranch_scc0",
        then_body,
        else_body: Some(sender),
    } = part
    else {
        return None;
    };
    let [fence, compare] = cfg.blocks[*header].insts.as_slice() else {
        return None;
    };
    let Fields::Sop { src, .. } = compare.fields(true) else {
        return None;
    };
    let &[wave @ Operand::Scalar { code: 10..=105, .. }, ZERO] = src.as_slice() else {
        return None;
    };
    let [
        [enable],
        [pm, zm, vm, ps, vs],
        [restore, wait, release, shift, pack, request],
    ] = side(cfg, sender, mask, 1, 5)?
    else {
        return None;
    };
    let [[acquire, read], [address, pl, vl, w1, pr, w2, vr], [end]] =
        side(cfg, then_body, mask, 2, 7)?
    else {
        return None;
    };
    let vp = vector(pm, "v_mov_b32", &[p])?;
    let at = vector(zm, "v_mov_b32", &[ZERO])?;
    let vv = vector(vm, "v_mov_b32", &[v])?;
    let from = vector(address, "v_mov_b32", &[ZERO])?;
    let rp = load(pl, from, 0)?;
    let rv = load(vl, from, 4)?;
    if fence.name()? != "s_barrier"
        || compare.name()? != "s_cmp_eq_i32"
        || wave == v
        || wave == p
        || result(enable, "s_mov_b64", &[mask])? != EXEC
        || result(read, "s_mov_b64", &[mask])? != EXEC
        || vp == at
        || vv == at
        || vp == vv
        || rp == from
        || rp == rv
        || !store(ps, at, vp, 0)
        || !store(vs, at, vv, 4)
        || result(restore, "s_mov_b64", &[ALL])? != EXEC
        || result(end, "s_mov_b64", &[ALL])? != EXEC
        || wait.name()? != "s_waitcnt_depctr"
        || release.name()? != "s_barrier"
        || acquire.name()? != "s_barrier"
        || result(shift, "s_lshl_b32", &[p, Operand::Const(140)])? != sg(8)
        || result(pack, "s_or_b32", &[sg(8), v])? != sg(124)
        || request.name()? != "s_sendmsg"
        || !matches!(request.fields(true), Fields::Sopp { imm: 9 })
        || w1.name()? != "s_waitcnt"
        || w2.name()? != "s_waitcnt"
        || result(pr, "v_readfirstlane_b32", &[rp])? != p
        || result(vr, "v_readfirstlane_b32", &[rv])? != v
    {
        return None;
    }
    Some(Exchange {
        wave,
        header: *header,
        temps: [vp, at, vv, from, rp, rv],
    })
}

fn indices(body: &[Instruction], verts: Operand) -> Option<[Operand; 3]> {
    let [dec, a, b, c, ab, abc, emit] = body else {
        return None;
    };
    if result(dec, "s_add_u32", &[verts, ALL])? != verts {
        return None;
    }
    let limit = |i: &Instruction| {
        let Fields::Valu(v) = i.fields(true) else {
            return None;
        };
        let x = v.dst?;
        (vector(i, "v_min_u32", &[verts, x])? == x).then_some(x)
    };
    let x = limit(a)?;
    let y = limit(b)?;
    let z = limit(c)?;
    let xy = vector(ab, "v_lshl_or_b32", &[y, Operand::Const(138), x])?;
    if x == y || x == z || y == z || xy == z {
        return None;
    }
    let xyz = vector(abc, "v_lshl_or_b32", &[z, Operand::Const(148), xy])?;
    matches!(emit.fields(true), Fields::Exp {
        target: 20,
        src: [Some(word), None, None, None],
        compr: false, ..
    } if word == xyz)
    .then_some([x, y, z])
}

fn first_lane(entry: &[Instruction]) -> Option<(Operand, u8)> {
    let mut it = entry
        .iter()
        .filter(|i| !matches!(i.name(), Some("v_nop" | "s_inst_prefetch")));
    if result(it.next()?, "s_mov_b64", &[ONE])? != EXEC {
        return None;
    }
    let mut test = it.next()?;
    let mask = if result(test, "s_mov_b64", &[EXEC]) == Some(SAVED) {
        test = it.next()?;
        SAVED
    } else {
        ONE
    };
    let dst = result(test, "s_and_b32", &[sg(3), Operand::Literal(0x0f000000)])?;
    let Operand::Scalar {
        code: reg @ 8..=105,
        ..
    } = dst
    else {
        return None;
    };
    (it.next().is_none() && (mask == ONE || reg >= 10)).then_some((mask, reg))
}

fn writes(i: &Instruction, name: &str, fields: &Fields, mask: Operand) -> Option<[bool; 128]> {
    let dst = match fields {
        Fields::Valu(v) => v.dst,
        Fields::Smem { data, .. } => *data,
        _ => None,
    };
    if let Some(Operand::Scalar { code, dwords }) = dst
        && u16::from(code) + u16::from(dwords) > 128
    {
        return None;
    }
    if matches!(i.encoding, Encoding::Exp | Encoding::Ds)
        || matches!(
            fields,
            Fields::Buffer { lds: true, .. } | Fields::Flat { lds: true, .. }
        )
        || name == "s_barrier"
        || name.starts_with("s_sendmsg")
        || name.contains("movrel")
        || name.contains("gpr_idx")
        || name.contains("swaprel")
    {
        return None;
    }
    let mut w = [false; 128];
    collect_liveness_rw(i, fields, name, true, &mut [false; 128], &mut w);
    (mask == ONE || !w[8] && !w[9]).then_some(w)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fact {
    Unknown,
    Wave,
    WaveBase,
    Same,
    SevenBits,
    OneTo128,
    Vertices,
    Primitives,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    FirstLane,
    Full,
    Low,
    Indexed,
    Masked,
    Frozen,
}

#[derive(Clone, Copy)]
struct Proof {
    sg: [Fact; 106],
    lane_zero: [bool; 256],
    phase: Phase,
    same_scc: bool,
    clear_scc: bool,
}

fn scalar(op: Operand, width: u8) -> Option<usize> {
    match op {
        Operand::Scalar {
            code: reg @ 10..=105,
            dwords,
        } if dwords == width && reg + width <= 106 => Some(usize::from(reg)),
        _ => None,
    }
}

impl Proof {
    fn initial(cfg: &Cfg, opts: &ShaderOptions, overwritten: u8) -> Self {
        let mut sg = [Fact::Unknown; 106];
        let user = u32::from(opts.user_sgpr_count).min(64u32.saturating_sub(opts.user_sgpr_base));
        for r in 10..8 + user as usize {
            if r != usize::from(overwritten) && cfg.live_in_sgprs[r] {
                sg[r] = Fact::Same;
            }
        }
        let mut lane_zero = [false; 256];
        lane_zero[5] = cfg.read_vgprs[5];
        Self {
            sg,
            lane_zero,
            phase: Phase::FirstLane,
            same_scc: false,
            clear_scc: false,
        }
    }

    fn meet(&mut self, other: &Self) -> Option<()> {
        if self.phase != other.phase {
            return None;
        }
        for (a, b) in self.sg.iter_mut().zip(other.sg) {
            if *a != b {
                *a = Fact::Unknown;
            }
        }
        for (a, b) in self.lane_zero.iter_mut().zip(other.lane_zero) {
            *a &= b;
        }
        self.same_scc &= other.same_scc;
        self.clear_scc &= other.clear_scc;
        Some(())
    }

    fn same(&self, op: Operand) -> bool {
        match op {
            Operand::Scalar {
                code: 125,
                dwords: 1,
            }
            | Operand::Const(128..=208 | 240..=248)
            | Operand::Literal(_) => true,
            Operand::Const(253) => self.same_scc,
            Operand::Vector { reg, dwords: 1 } => self.lane_zero[usize::from(reg)],
            Operand::Scalar { code, dwords } => self
                .sg
                .get(usize::from(code)..usize::from(code) + usize::from(dwords))
                .is_some_and(|s| {
                    s.iter()
                        .all(|x| matches!(x, Fact::Same | Fact::SevenBits | Fact::OneTo128))
                }),
            _ => false,
        }
    }

    fn scalar_op(&mut self, name: &str, dst: Option<Operand>, src: &[Operand]) -> Option<()> {
        use Fact::*;
        let get = |op| scalar(op, 1).map_or(Unknown, |r| self.sg[r]);
        let fact = match (name, src) {
            ("s_bfe_u32", &[s, Operand::Literal(0x40018)]) if s == sg(3) => Wave,
            ("s_lshl_b32", &[x, Operand::Const(134)]) if get(x) == Wave => WaveBase,
            _ if !src.iter().all(|&op| self.same(op)) => return None,
            ("s_and_b32", &[_, Operand::Literal(0x7f)])
            | ("s_bfe_u32", &[_, Operand::Literal(0x70007)]) => SevenBits,
            ("s_add_u32", &[x, ONE]) if get(x) == SevenBits => OneTo128,
            ("s_min_u32", &[x, y]) if get(x) == OneTo128 && get(y) == OneTo128 => OneTo128,
            ("s_cselect_b32", &[ZERO, x]) if self.clear_scc => get(x),
            ("s_cselect_b32", _) if self.same_scc => Same,
            (
                "s_bitcmp0_b32" | "s_cmp_lt_u32" | "s_cmp_lg_i32" | "s_cmp_ge_u32" | "s_cmp_eq_i32"
                | "s_mul_hi_u32" | "s_sub_i32" | "s_mul_i32" | "s_pack_ll_b32_b16"
                | "s_pack_hh_b32_b16" | "s_or_b32" | "s_lshl_b32" | "s_lshr_b32" | "s_add_u32"
                | "s_and_b32" | "s_mov_b32",
                _,
            ) => Same,
            _ => return None,
        };
        if inst_writes_scc(name) {
            self.clear_scc =
                matches!((name, src), ("s_cmp_eq_i32", &[x, ZERO]) if get(x) == OneTo128);
            self.same_scc = !matches!(fact, Wave | WaveBase);
        }
        if let Some(d) = dst {
            self.sg[scalar(d, 1)?] = fact;
        }
        Some(())
    }

    fn step(&mut self, i: &Instruction, mask: Operand) -> Option<()> {
        use Phase::*;
        let name = i.name()?;
        let fields = i.fields(true);
        if matches!(name, "s_mov_b32" | "s_mov_b64")
            && let Fields::Sop {
                dst: Some(d), src, ..
            } = &fields
            && let &[s] = src.as_slice()
        {
            let width = if name == "s_mov_b64" { 2 } else { 1 };
            if let (Some(d), Some(s)) = (scalar(*d, width), scalar(s, width)) {
                self.sg.copy_within(s..s + usize::from(width), d);
                return Some(());
            }
        }
        if self.phase == Frozen {
            let w = writes(i, name, &fields, mask)?;
            for (slot, kill) in self.sg.iter_mut().zip(w) {
                if kill {
                    *slot = Fact::Unknown;
                }
            }
            return Some(());
        }
        let full = matches!(self.phase, Full | Low | Indexed);
        match fields {
            Fields::Sopp { .. } if matches!(name, "s_waitcnt" | "s_clause") => (),
            Fields::Sop {
                dst: Some(EXEC),
                src,
                ..
            } if name == "s_mov_b64" && src == [ALL] && self.phase == FirstLane => {
                self.phase = Full
            }
            Fields::Sop { dst, src, .. } => self.scalar_op(name, dst, &src)?,
            Fields::Smem {
                data: Some(d @ Operand::Scalar { dwords, .. }),
                base,
                soffset,
                ..
            } if matches!(
                name,
                "s_load_dwordx4" | "s_buffer_load_dword" | "s_buffer_load_dwordx2"
            ) && self.same(base)
                && self.same(soffset) =>
            {
                let start = scalar(d, dwords)?;
                self.sg[start..start + usize::from(dwords)].fill(Fact::Same);
            }
            Fields::Buffer {
                data:
                    Some(Operand::Vector {
                        reg: r @ 1..,
                        dwords: 1,
                    }),
                addr,
                rsrc,
                soffset,
                lds: false,
                tfe: false,
                idxen: true,
                offen: false,
                ..
            } if full
                && name == "buffer_load_format_x"
                && self.same(addr)
                && self.same(rsrc)
                && self.same(soffset) =>
            {
                self.lane_zero[usize::from(r)] = true
            }
            Fields::Valu(v) if full && plain(&v) => match (name, v.dst?, v.src.as_slice()) {
                ("v_mbcnt_lo_u32_b32", LANE, &[ALL, x])
                    if self.phase == Full && self.sg[scalar(x, 1)?] == Fact::WaveBase =>
                {
                    self.phase = Low
                }
                ("v_mbcnt_hi_u32_b32", LANE, &[ALL, LANE]) if self.phase == Low => {
                    self.phase = Indexed
                }
                ("v_cmpx_gt_u32", EXEC, &[x, LANE]) if self.phase == Indexed && self.same(x) => {
                    self.phase = Masked
                }
                ("v_readfirstlane_b32", d, &[x]) if self.same(x) => {
                    self.sg[scalar(d, 1)?] = Fact::Same
                }
                (
                    "v_mov_b32" | "v_cvt_f32_u32" | "v_rcp_f32" | "v_mul_f32" | "v_cvt_u32_f32",
                    Operand::Vector {
                        reg: r @ 1..,
                        dwords: 1,
                    },
                    src,
                ) if src.iter().all(|&x| self.same(x)) => self.lane_zero[usize::from(r)] = true,
                _ => return None,
            },
            _ => return None,
        }
        Some(())
    }

    fn freeze(&mut self, [v, p]: [usize; 2]) -> Option<()> {
        if !matches!(self.phase, Phase::Indexed | Phase::Masked)
            || self.sg[v] != Fact::OneTo128
            || self.sg[p] != Fact::OneTo128
        {
            return None;
        }
        self.sg[v] = Fact::Vertices;
        self.sg[p] = Fact::Primitives;
        self.phase = Phase::Frozen;
        Some(())
    }
}

fn prove_exchange(
    cfg: &Cfg,
    start: usize,
    transfer: &Exchange,
    (mask, overwritten): (Operand, u8),
    counts: [Operand; 2],
    opts: &ShaderOptions,
) -> Option<()> {
    let end = transfer.header;
    if start >= end {
        return None;
    }
    let root = scalar(transfer.wave, 1)?;
    let regs @ [v, p] = [scalar(counts[0], 1)?, scalar(counts[1], 1)?];
    let mut lane = [false; 256];
    lane[0] = true;
    let mut incoming = vec![None; end + 1];
    incoming[start] = Some(Proof::initial(cfg, opts, overwritten));
    for id in start..end {
        let block = &cfg.blocks[id];
        let mut state = incoming[id].take()?;
        for i in &block.insts {
            if state.phase == Phase::Frozen && inst_writes_any_vgpr(i, true, &lane) {
                return None;
            }
            state.step(i, mask)?;
        }
        match block.term {
            Terminator::Jump(_) => (),
            Terminator::Branch {
                cond_op: "s_cbranch_scc0" | "s_cbranch_scc1",
                ..
            } if state.same_scc => (),
            Terminator::Branch { .. } if state.phase == Phase::Frozen => (),
            Terminator::Branch { .. } => state.freeze(regs)?,
            _ => return None,
        }
        for next in cfg.successors(id) {
            if next <= id || next > end {
                return None;
            }
            match &mut incoming[next] {
                Some(known) => known.meet(&state)?,
                dest => *dest = Some(state),
            }
        }
    }
    let mut state = incoming[end]?;
    if state.phase != Phase::Frozen {
        state.freeze(regs)?;
    }
    (state.sg[root] == Fact::Wave
        && state.sg[v] == Fact::Vertices
        && state.sg[p] == Fact::Primitives)
        .then_some(())
}

fn vertices(
    opts: &ShaderOptions,
    body: &[Instruction],
    temps: [Operand; 6],
    counts: [Operand; 2],
    triangle: [Operand; 3],
) -> Option<()> {
    let mut position = false;
    let first_prim = ((opts.vs_out_config >> 1) & 31) as u8 + 1;
    let mut dead = temps.map(Some);
    for i in body {
        match i.fields(true) {
            Fields::Sopp { .. } if i.name()? == "s_waitcnt" => (),
            Fields::Valu(v) if i.name()? == "v_mov_b32" && plain(&v) => {
                let Some(
                    dst @ Operand::Vector {
                        reg: 1..,
                        dwords: 1,
                    },
                ) = v.dst
                else {
                    return None;
                };
                let &[src] = v.src.as_slice() else {
                    return None;
                };
                if dead.contains(&Some(src))
                    || counts.contains(&src)
                    || src == sg(8)
                    || triangle.contains(&dst)
                {
                    return None;
                }
                for temp in &mut dead {
                    if *temp == Some(dst) {
                        *temp = None;
                    }
                }
            }
            Fields::Exp {
                target, src, compr, ..
            } => {
                if src.iter().flatten().any(|r| dead.contains(&Some(*r))) {
                    return None;
                }
                match target {
                    12 if !compr && src.iter().all(Option::is_some) => position = true,
                    13 | 14 => (),
                    32..=63 if opts.vs_out_config & 0x1f00 == 0 || target - 32 < first_prim => (),
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    position.then_some(())
}

#[derive(Clone, Copy)]
pub(crate) enum Counts {
    Exact([Operand; 3]),
    Shared([u8; 2]),
}

fn shared_counts(
    cfg: &Cfg,
    start: usize,
    transfer: &Exchange,
    mask: Operand,
    counts: [Operand; 2],
) -> Option<Counts> {
    let wave = scalar(transfer.wave, 1)?;
    let [v, p] = [scalar(counts[0], 1)?, scalar(counts[1], 1)?];
    if start != 3 || start >= transfer.header || !cfg.uses_lds {
        return None;
    }
    let mut defined = false;
    for id in start..transfer.header {
        let block = &cfg.blocks[id];
        let forward = |to| id < to && to <= transfer.header;
        match block.term {
            Terminator::Jump(to) if forward(to) => (),
            Terminator::Branch { taken, not_taken, .. } if forward(taken) && forward(not_taken) => (),
            _ => return None,
        }
        for i in &block.insts {
            let w = writes(i, i.name()?, &i.fields(true), mask)?;
            if w[3] {
                return None;
            }
            if w[wave] {
                if defined || id != start
                    || result(i, "s_bfe_u32", &[sg(3), Operand::Literal(0x40018)])? != transfer.wave
                {
                    return None;
                }
                defined = true;
            }
        }
    }
    defined.then_some(Counts::Shared([v as u8, p as u8]))
}

pub(crate) fn counts(
    cfg: &Cfg,
    items: &[Region],
    opts: &ShaderOptions,
    [vs, ps]: &[ExportGuard<'_>; 2],
) -> Option<Counts> {
    if opts.mesh_statistics
        || !opts.wave64
        || !cfg.live_in_sgprs[3]
        || opts.mesh_topology != MeshTopology::Triangles
        || opts.mesh_max_vertices != 128
        || opts.mesh_max_primitives != 128
        || opts.ngg_es_verts != 128
        || opts.payload_bytes != 0
        || vs.lane != LANE
        || ps.lane != LANE
        || vs.count == ps.count
    {
        return None;
    }
    let counts = [vs.count, ps.count];
    let [_, init, .., part, _, _, _] = items else {
        return None;
    };
    let (Region::If { header: start, .. } | Region::Block(start)) = init else {
        return None;
    };
    let entry @ (mask, _) = first_lane(&cfg.blocks[0].insts)?;
    let transfer = exchange(cfg, part, mask, vs.count, ps.count)?;
    let triangle = indices(ps.body, vs.count)?;
    if triangle.iter().any(|reg| transfer.temps.contains(reg)) {
        return None;
    }
    vertices(opts, vs.body, transfer.temps, counts, triangle)?;
    if prove_exchange(cfg, *start, &transfer, entry, counts, opts).is_some() {
        return Some(Counts::Exact(triangle));
    }
    if vs.body.len() != 1 || opts.target.gfx != super::HostGfx::Gfx12 || opts.target.uniform_mesh_outputs {
        return None;
    }
    shared_counts(cfg, *start, &transfer, mask, counts)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TriangleLoad {
    pub header: usize,
    pub site: usize,
    pub value: Option<u32>,
    count: u8,
    first: u8,
    base: u8,
    descriptor: u8,
}

fn survives_vertices(cfg: &Cfg, start: usize, end: usize, inputs: [u8; 7]) -> Option<()> {
    if start >= end
        || !matches!(cfg.blocks[start].term, Terminator::Branch { taken, not_taken, .. } if taken == end && not_taken == start + 1)
    {
        return None;
    }
    let identity: [u8; 106] = std::array::from_fn(|r| r as u8);
    let mut incoming = vec![None; end + 1];
    incoming[start + 1] = Some(identity);
    let mut lane = [false; 256];
    lane[0] = true;
    for id in start + 1..end {
        let mut state = incoming[id].take()?;
        for i in &cfg.blocks[id].insts {
            let name = i.name()?;
            let fields = i.fields(true);
            match &fields {
                Fields::Sop { .. } | Fields::Valu(_) => (),
                Fields::Sopp { .. } if matches!(name, "s_waitcnt" | "s_clause" | "s_nop") => (),
                Fields::Smem { cache, .. }
                | Fields::Buffer { cache, .. }
                | Fields::Image { cache, .. }
                    if *cache == Default::default()
                        && (name.contains("_load") || name == "image_sample_lz") =>
                {
                    ()
                }
                _ => return None,
            }
            if inst_writes_any_vgpr(i, true, &lane) {
                return None;
            }
            if let Fields::Sop {
                dst: Some(d), src, ..
            } = &fields
                && matches!(name, "s_mov_b32" | "s_mov_b64")
                && let &[s] = src.as_slice()
            {
                let n = if name == "s_mov_b32" { 1 } else { 2 };
                if let (Some(from), Some(to)) = (scalar(s, n), scalar(*d, n)) {
                    state.copy_within(from..from + usize::from(n), to);
                    continue;
                }
            }
            for (origin, written) in state.iter_mut().zip(writes(i, name, &fields, ONE)?) {
                if written {
                    *origin = u8::MAX;
                }
            }
        }
        if !matches!(
            cfg.blocks[id].term,
            Terminator::Branch { .. } | Terminator::Jump(_)
        ) {
            return None;
        }
        for next in cfg.successors(id) {
            if next <= id || next > end {
                return None;
            }
            if let Some(merged) = &mut incoming[next] {
                for (a, b) in merged.iter_mut().zip(state) {
                    if *a != b {
                        *a = u8::MAX;
                    }
                }
            } else {
                incoming[next] = Some(state);
            }
        }
    }
    let joined = incoming[end]?;
    inputs
        .into_iter()
        .all(|r| joined[usize::from(r)] == r)
        .then_some(())
}

impl super::lower::LoweringCtx<'_> {
    pub(super) fn triangle_load(&self, rest: &[Region]) -> Option<TriangleLoad> {
        use Operand::Literal;
        if self.opts.target.gfx != super::HostGfx::Gfx12
            || !self.native_buffers()
            || self.opts.card_check.is_some()
            || self.opts.probe.is_some()
            || self.harness.is_some()
            || self.rq.is_active()
            || self.cfg.uses_dynamic_vgprs
            || self.lane_gate.is_some()
            || self.opts.card_range.is_some()
            || self.quads
            || self.resource_barrier_memory != 0
        {
            return None;
        }
        let [
            ..,
            Region::If {
                header,
                cond_op: "s_cbranch_execz",
                then_body: skipped,
                ..
            },
            Region::If {
                header: gate,
                cond_op: "s_cbranch_execz",
                then_body: empty,
                else_body: Some(body),
            },
        ] = rest
        else {
            return None;
        };
        if ![skipped, empty]
            .iter()
            .all(|arm| matches!(arm.as_ref(), Region::Seq(s) if s.is_empty()))
        {
            return None;
        }
        let Region::Block(body) = **body else {
            return None;
        };
        let [reset, compare] = self.cfg.blocks[*gate].insts.as_slice() else {
            return None;
        };
        let Fields::Valu(cmp) = compare.fields(true) else {
            return None;
        };
        let count = *cmp.src.first()?;
        if result(reset, "s_mov_b64", &[ALL])? != EXEC
            || result(compare, "v_cmpx_gt_u32", &[count, LANE])? != EXEC
        {
            return None;
        }
        let [shift, p, q, r, s, scale, mode, clear, load, ..] =
            self.cfg.blocks[body].insts.as_slice()
        else {
            return None;
        };
        let Fields::Buffer {
            data: Some(Operand::Vector { dwords: 1, .. }),
            addr,
            rsrc,
            soffset: ZERO,
            offset: 0,
            offen: true,
            idxen: false,
            format: None,
            lds: false,
            tfe: false,
            cache,
        } = load.fields(true)
        else {
            return None;
        };
        if load.name()? != "buffer_load_dword"
            || cache != Default::default()
            || !self.plain_scalar_load(load.offset)
        {
            return None;
        }
        let descriptor = scalar(rsrc, 4)? as u8;
        let [w1, w2, w3] = [1, 2, 3].map(|n| sg(descriptor + n));
        let early = p.name()? == "v_add_nc_u32";
        let (add, extract, clamp, mask) = if early { (p, q, r, s) } else { (s, p, q, r) };
        let Fields::Valu(a) = shift.fields(true) else {
            return None;
        };
        let Fields::Valu(b) = add.fields(true) else {
            return None;
        };
        let first = *a.src.first()?;
        let base = *b.src.first()?;
        let temp = result(extract, "s_bfe_u32", &[w1, Literal(0xe0010)])?;
        let tmp = scalar(temp, 1)? as u8;
        if (descriptor..descriptor + 4).contains(&tmp)
            || (!early && (base == temp || base == w3))
            || vector(shift, "v_add_lshl_u32", &[first, LANE, Operand::Const(130)])? != addr
            || vector(add, "v_add_nc_u32", &[base, addr])? != addr
            || result(clamp, "s_max_u32", &[temp, ONE])? != temp
            || result(mask, "s_and_b32", &[w3, Literal(0xcfffffff)])? != w3
            || result(scale, "s_mul_i32", &[w2, temp])? != w2
            || result(mode, "s_or_b32", &[w3, Literal(0x30000000)])? != w3
            || result(clear, "s_and_b32", &[w1, Literal(0xc000ffff)])? != w1
        {
            return None;
        }
        let count = scalar(count, 1)? as u8;
        let first = scalar(first, 1)? as u8;
        let base = scalar(base, 1)? as u8;
        survives_vertices(
            self.cfg,
            *header,
            *gate,
            [
                count,
                first,
                base,
                descriptor,
                descriptor + 1,
                descriptor + 2,
                descriptor + 3,
            ],
        )?;
        Some(TriangleLoad {
            header: *header,
            site: load.offset,
            value: None,
            count,
            first,
            base,
            descriptor,
        })
    }

    pub(super) fn read_triangle_word(&mut self, source: TriangleLoad) -> u32 {
        use super::ops::*;
        let ty = self.b.ty_u32();
        let pred = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(1);
        let two = self.b.const_u32(2);
        let count = self.read_sgpr(source.count);
        let lane = self.read_vgpr(0);
        let first = self.read_sgpr(source.first);
        let base = self.read_sgpr(source.base);
        let [w0, w1, w2, w3] = [0, 1, 2, 3].map(|n| self.read_sgpr(source.descriptor + n));
        let active = self.b.emit_res(OP_U_GREATER_THAN, pred, &[count, lane]);
        let skip = self.b.current_label();
        let read = self.b.alloc_id();
        let join = self.b.alloc_id();
        self.b.selection_merge_lanes(join);
        self.b.branch_cond(active, read, join);
        self.b.label(read);
        let idx = self.b.emit_res(OP_I_ADD, ty, &[first, lane]);
        let bytes = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, ty, &[idx, two]);
        let at = self.b.emit_res(OP_I_ADD, ty, &[base, bytes]);
        let shift = self.b.const_u32(16);
        let low14 = self.b.const_u32(0x3fff);
        let high = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, ty, &[w1, shift]);
        let stride = self.b.emit_res(OP_BITWISE_AND, ty, &[high, low14]);
        let stride = self.b.glsl(ty, GLSL_U_MAX, &[stride, one]);
        let extent = self.b.emit_res(OP_I_MUL, ty, &[w2, stride]);
        let preserve = self.b.const_u32(0xc000ffff);
        let upper = self.b.emit_res(OP_BITWISE_AND, ty, &[w1, preserve]);
        let oob = self.b.const_u32(0x30000000);
        let mode = self.b.emit_res(OP_BITWISE_OR, ty, &[w3, oob]);
        let known = self
            .buffer_modes
            .get(&source.site)
            .copied()
            .unwrap_or_default();
        let desc = self.native_raw_vsharp([w0, upper, extent, mode], !known.ignores_index(), known);
        let word = self.native_load(RAW_DESC_DIM_BUFFER, desc, [at, zero, zero], 0, 1)[0];
        self.b.branch(join);
        self.b.label(join);
        self.b.phi(ty, &[(zero, skip), (word, read)])
    }
}

struct HeaderRead {
    descriptor: usize,
    buffer: usize,
    base: [Operand; 2],
    offset: i32,
}

#[derive(Clone, Copy)]
struct HeaderState([Option<Operand>; 106]);

impl HeaderState {
    fn walk(&mut self, body: &[Instruction], width: u8) -> Option<Option<HeaderRead>> {
        let mut descriptor = None;
        for i in body {
            let name = i.name()?;
            let fields = i.fields(true);
            let mut written = [false; 128];
            super::cfg::collect_sgpr_rw(&fields, name, &mut [false; 128], &mut written);
            let mut value = None;
            match fields {
                Fields::Sop {
                    dst: Some(d), src, ..
                } if name == "s_mov_b32" => {
                    let &[s] = src.as_slice() else { return None };
                    let from = if s == ZERO {
                        Some(ZERO)
                    } else {
                        self.0[scalar(s, 1)?]
                    };
                    value = Some((scalar(d, 1)?, from));
                }
                Fields::Smem {
                    data: Some(d),
                    base,
                    offset,
                    soffset,
                    cache,
                } if cache == Default::default() => {
                    if width == 0 {
                        if !matches!(name, "s_load_dwordx4" | "s_buffer_load_dword") {
                            return None;
                        }
                    } else if soffset != sg(crate::gfx10::NULL) {
                        return None;
                    } else if name == "s_load_dwordx4" && descriptor.is_none() {
                        let r = scalar(base, 2)?;
                        let base = [self.0[r]?, self.0[r + 1]?];
                        descriptor = Some((i.offset, scalar(d, 4)?, base, offset));
                    } else if offset == 0
                        && matches!(
                            (name, width),
                            ("s_buffer_load_dword", 1) | ("s_buffer_load_dwordx2", 2)
                        )
                    {
                        let (descriptor, reg, address, offset) = descriptor?;
                        if scalar(base, 4)? != reg {
                            return None;
                        }
                        scalar(d, width)?;
                        return Some(Some(HeaderRead {
                            descriptor,
                            buffer: i.offset,
                            base: address,
                            offset,
                        }));
                    } else {
                        return None;
                    }
                }
                Fields::Buffer {
                    cache,
                    lds: false,
                    tfe: false,
                    ..
                } if name == "buffer_load_format_x" && cache == Default::default() => (),
                Fields::Sopp { .. } if matches!(name, "s_waitcnt" | "s_clause") => (),
                Fields::Sop { .. }
                    if matches!(
                        name,
                        "s_mov_b64"
                            | "s_bfe_u32"
                            | "s_bitcmp0_b32"
                            | "s_and_b32"
                            | "s_cmp_lt_u32"
                            | "s_mul_i32"
                            | "s_lshl_b32"
                            | "s_lshr_b32"
                            | "s_add_u32"
                            | "s_pack_ll_b32_b16"
                    ) =>
                {
                    ()
                }
                Fields::Valu(_)
                    if matches!(
                        name,
                        "v_mbcnt_lo_u32_b32"
                            | "v_mbcnt_hi_u32_b32"
                            | "v_mov_b32"
                            | "v_readfirstlane_b32"
                    ) =>
                {
                    ()
                }
                _ => return None,
            }
            if let Some((origin, start, ..)) = descriptor
                && origin != i.offset
                && written[start..start + 4].contains(&true)
            {
                return None;
            }
            for (v, kill) in self.0.iter_mut().zip(written) {
                if kill {
                    *v = None;
                }
            }
            if let Some((reg, input)) = value {
                self.0[reg] = input;
            }
        }
        (width == 0).then_some(None)
    }
}

#[derive(Debug)]
pub(crate) struct Meshlet {
    descriptors: [usize; 2],
    buffers: [usize; 2],
    descriptor: [u32; 4],
    header: [u32; 2],
}

impl Meshlet {
    pub fn words(&self, offset: usize) -> Option<[u32; 4]> {
        if self.descriptors.contains(&offset) {
            Some(self.descriptor)
        } else if self.buffers.contains(&offset) {
            Some([self.header[0], self.header[1], 0, 0])
        } else {
            None
        }
    }
}

impl super::lower::LoweringCtx<'_> {
    pub(crate) fn meshlet_header(&mut self, rest: &[Region]) -> Option<Meshlet> {
        use super::ops::*;
        if self.opts.target.gfx != super::HostGfx::Gfx12
            || !self.native_buffers()
            || self.opts.card_check.is_some()
        {
            return None;
        }
        let [
            Region::If {
                header,
                cond_op: "s_cbranch_scc0",
                then_body,
                else_body: Some(other),
            },
            Region::If {
                header: join,
                cond_op: "s_cbranch_execz",
                ..
            },
            ..,
        ] = rest
        else {
            return None;
        };
        let (Region::Block(mapped), Region::Block(direct)) = (&**then_body, &**other) else {
            return None;
        };
        let blocks = &self.cfg.blocks;
        let Terminator::Branch {
            taken, not_taken, ..
        } = blocks[*header].term
        else {
            return None;
        };
        if (taken, not_taken) != (*mapped, *direct)
            || !matches!(blocks[*direct].term, Terminator::Jump(to) if to == *join)
            || !matches!(blocks[*mapped].term, Terminator::Jump(to) if to == *join)
        {
            return None;
        }
        let block = |id: usize| &blocks[id].insts;
        let mut state = HeaderState(std::array::from_fn(|k| Some(sg(k as u8))));
        let _ = state.walk(block(*header), 0)?;
        let mut prefix = state;
        let first = prefix.walk(block(*direct), 1)??;
        let mut alternate = state;
        let _ = state.walk(block(*direct), 0)?;
        let _ = alternate.walk(block(*mapped), 0)?;
        for (v, other) in state.0.iter_mut().zip(alternate.0) {
            if *v != other {
                *v = None;
            }
        }
        let both = state.walk(block(*join), 2)??;
        if (first.base, first.offset) != (both.base, both.offset) {
            return None;
        }
        let descriptors = [first.descriptor, both.descriptor];
        let buffers = [first.buffer, both.buffer];
        if descriptors
            .into_iter()
            .chain(buffers)
            .any(|offset| !self.plain_scalar_load(offset))
        {
            return None;
        }
        let [lo, hi] = both.base.map(|s| self.read_op_u32(&s));
        let ty = self.b.ty_u64();
        let pointer = self.pack_u64(lo, hi);
        let align = self.b.const_u64(!3);
        let base = self.b.emit_res(OP_BITWISE_AND, ty, &[pointer, align]);
        let offset = self.b.const_u64(i64::from(both.offset & !3) as u64);
        let address = self.b.emit_res(OP_I_ADD, ty, &[base, offset]);
        let words = self.load_words(address, 4, true);
        let descriptor = std::array::from_fn(|i| words[i]);
        let [w0, w1, records, _] = descriptor;
        let desc = self.native_scalar_vsharp(w0, w1, records);
        let zero = self.b.const_u32(0);
        let flags = RAW_DESC_DIM_BUFFER | RAW_DESC_FLAG_SCALAR;
        let words = self.native_load(flags, desc, [zero; 3], 0, 2);
        Some(Meshlet {
            descriptors,
            buffers,
            descriptor,
            header: [words[0], words[1]],
        })
    }
}

fn load_arm(r: &Region) -> Option<(Option<[usize; 3]>, usize)> {
    match r {
        Region::Block(id) => Some((None, *id)),
        Region::Seq(items) => {
            let [
                Region::If {
                    header,
                    cond_op: "s_cbranch_scc0",
                    then_body,
                    else_body: Some(other),
                },
                Region::Block(tail),
            ] = items.as_slice()
            else {
                return None;
            };
            let (Region::Block(t), Region::Block(f)) = (&**then_body, &**other) else {
                return None;
            };
            Some((Some([*header, *t, *f]), *tail))
        }
        _ => None,
    }
}

impl super::lower::LoweringCtx<'_> {
    fn store_offsets(&self, left: &Region, right: &Region) -> Option<(usize, u32, u32)> {
        let (Region::Block(x), Region::Block(y)) = (left, right) else {
            return None;
        };
        if self.wave64 || self.quads || self.cfg.uses_dynamic_vgprs || self.lane_gate.is_some()
            || self.opts.strip_custom_ext_for_validation || !self.native_buffers()
            || self.coherent
            || self.exec_in.get(*x).is_none()
            || self.exec_in.get(*x) != self.exec_in.get(*y)
        {
            return None;
        }
        let (a, b) = (&self.cfg.blocks[*x], &self.cfg.blocks[*y]);
        if !matches!((&a.term, &b.term), (Terminator::Jump(p), Terminator::Jump(q)) if p == q) {
            return None;
        }
        let (i, l) = a.insts.split_first()?;
        let (j, r) = b.insts.split_first()?;
        let load = |inst: &Instruction| match inst.fields(false) {
            Fields::Smem {
                data: Some(dst @ Operand::Scalar { code: 0..=102, dwords: 4 }),
                base: base @ Operand::Scalar { code: 0..=104, dwords: 2 },
                offset,
                soffset: Operand::Scalar { code: crate::gfx10::NULL, .. },
                cache,
            } if inst.name() == Some("s_load_dwordx4") && cache == Default::default()
                && offset >= 0 && offset & 3 == 0 && self.plain_scalar_load(inst.offset) =>
            {
                Some((dst, base, offset as u32))
            }
            _ => None,
        };
        let (dst, base, first) = load(i)?;
        let (other, source, second) = load(j)?;
        if (dst, base) != (other, source) || first == second || l.len() != r.len() {
            return None;
        }
        let (store, tail) = l.split_last()?;
        let (other_store, _) = r.split_last()?;
        if !l.iter().zip(r).all(|(u, v)| u.words == v.words)
            || !matches!(store.name()?, "buffer_store_dword" | "buffer_store_dwordx2"
                | "buffer_store_dwordx3" | "buffer_store_dwordx4")
            || !matches!(store.fields(false), Fields::Buffer {
                rsrc, lds: false, tfe: false, ..
            } if rsrc == dst)
            || !self.plain_scalar_load(store.offset) || !self.plain_scalar_load(other_store.offset)
            || self.buffer_modes.get(&store.offset) != self.buffer_modes.get(&other_store.offset)
        {
            return None;
        }
        for inst in tail {
            match inst.name()? {
                "s_waitcnt" => (),
                "v_mov_b32" | "v_lshrrev_b64"
                    if matches!(inst.fields(false), Fields::Valu(v) if plain(&v)) => (),
                "s_bfe_u32" | "s_max_u32" | "s_and_b32" | "s_or_b32" | "s_mov_b32" | "s_mul_i32"
                    if matches!(inst.fields(false), Fields::Sop {
                        dst: Some(Operand::Scalar { code: 0..=105, dwords: 1 }), ..
                    }) => (),
                _ => return None,
            }
        }
        Some((i.offset, first, second))
    }

    pub(super) fn load_addends(&self, left: &Region, right: &Region) -> Option<(usize, u32, u32)> {
        if self.opts.stage == super::ShaderStage::Compute {
            return self.store_offsets(left, right);
        }
        let (a, last) = load_arm(left)?;
        let (b, other) = load_arm(right)?;
        if a.is_some() != b.is_some() {
            return None;
        }
        let mut addends = None;
        let blocks = a.into_iter().flatten().zip(b.into_iter().flatten());
        for (x, y) in blocks.chain([(last, other)]) {
            let left = &self.cfg.blocks[x].insts;
            let right = &self.cfg.blocks[y].insts;
            if left.len() != right.len() {
                return None;
            }
            for (i, j) in left.iter().zip(right) {
                let op = i.name()?;
                if i.words != j.words {
                    if x != last || addends.is_some() || op != "s_addk_i32" || j.name()? != op {
                        return None;
                    }
                    let immediate = |i: &Instruction| match i.fields(self.wave64) {
                        Fields::Sop {
                            dst: Some(d),
                            imm: Some(k),
                            ..
                        } => Some((d, k as i16)),
                        _ => None,
                    };
                    let (reg, l) = immediate(i)?;
                    let (dst, r) = immediate(j)?;
                    if dst != reg || scalar(reg, 1).is_none() {
                        return None;
                    }
                    addends = Some((i.offset, reg, l, r));
                    continue;
                }
                match i.fields(self.wave64) {
                    Fields::Sopp { .. } if op == "s_waitcnt" => (),
                    Fields::Smem {
                        cache,
                        data: Some(d),
                        ..
                    } if matches!(op, "s_load_dwordx4" | "s_buffer_load_dword")
                        && cache == Default::default()
                        && self.plain_scalar_load(i.offset)
                        && self.plain_scalar_load(j.offset) =>
                    {
                        scalar(d, if op == "s_load_dwordx4" { 4 } else { 1 })?;
                    }
                    Fields::Sop { dst, .. }
                        if matches!(
                            op,
                            "s_cmp_lg_i32"
                                | "s_cmp_lt_i32"
                                | "s_cselect_b32"
                                | "s_mov_b32"
                                | "s_mul_i32"
                                | "s_mulk_i32"
                                | "s_add_u32"
                                | "s_pack_hh_b32_b16"
                        ) =>
                    {
                        if let Some(d) = dst {
                            scalar(d, 1)?;
                        }
                    }
                    _ => return None,
                }
            }
        }
        let (site, reg, l, r) = addends?;
        let load = self.cfg.blocks[last].insts.last()?;
        (load.name()? == "s_buffer_load_dword"
            && matches!(load.fields(self.wave64), Fields::Smem { soffset, .. } if soffset == reg))
        .then_some((site, i32::from(l) as u32, i32::from(r) as u32))
    }
}

fn two_arms(r: &Region) -> Option<(usize, &'static str, [usize; 2])> {
    let Region::If {
        header,
        cond_op,
        then_body,
        else_body: Some(other),
    } = r
    else {
        return None;
    };
    let (Region::Block(t), Region::Block(f)) = (&**then_body, &**other) else {
        return None;
    };
    Some((*header, cond_op, [*t, *f]))
}

fn same_zero(body: &[Instruction]) -> Option<()> {
    const VCC: Operand = Operand::Scalar {
        code: 106,
        dwords: 2,
    };
    let mut masked = false;
    for i in body.iter().rev() {
        let name = i.name()?;
        let fields = i.fields(true);
        let writes = writes(i, name, &fields, ONE)?;
        if !matches!(
            name,
            "v_add_f32"
                | "v_mul_f32"
                | "v_fma_f32"
                | "v_fmac_f32"
                | "v_fma_mixlo_f16"
                | "v_fma_mixhi_f16"
                | "v_cvt_f16_f32"
                | "v_rsq_f32"
                | "s_waitcnt"
                | "s_pack_hh_b32_b16"
                | "s_and_b64"
                | "v_cmp_ge_f32"
        ) {
            return None;
        }
        if writes[126] || writes[127] {
            return None;
        }
        if writes[106] || writes[107] {
            return (masked
                && name.starts_with("v_cmp_")
                && matches!(fields, Fields::Valu(v) if v.dst==Some(VCC)))
            .then_some(());
        }
        if !masked && inst_writes_scc(name) {
            scalar(result(i, "s_and_b64", &[VCC, EXEC])?, 2)?;
            masked = true;
        }
    }
    None
}

impl super::lower::LoweringCtx<'_> {
    fn saved_condition(&self, arm: usize) -> Option<Operand> {
        let mut saved = None;
        for i in &self.cfg.blocks[arm].insts {
            let name = i.name()?;
            let fields = i.fields(true);
            let written = writes(i, name, &fields, ONE)?;
            if written[126] || written[127] {
                return None;
            }
            match &fields {
                Fields::Sop { dst: Some(d), .. }
                    if matches!(
                        name,
                        "s_mov_b32"
                            | "s_mul_i32"
                            | "s_add_u32"
                            | "s_lshl_b32"
                            | "s_lshl2_add_u32"
                            | "s_bfm_b64"
                    ) =>
                {
                    scalar(*d, if name == "s_bfm_b64" { 2 } else { 1 })?;
                }
                Fields::Sopp { .. } if name == "s_waitcnt" => (),
                Fields::Valu(v)
                    if matches!(name, "v_cvt_u32_f32" | "v_readfirstlane_b32") && plain(v) =>
                {
                    ()
                }
                Fields::Smem {
                    data: Some(d),
                    cache,
                    ..
                } if matches!(name, "s_load_dwordx4" | "s_buffer_load_dwordx4")
                    && *cache == Default::default()
                    && self.plain_scalar_load(i.offset) =>
                {
                    scalar(*d, 4)?;
                }
                _ => return None,
            }
            if let Some(d) = saved {
                if written[scalar(d, 1)?] {
                    return None;
                }
            } else if let Some(d) = result(i, "s_mov_b32", &[Operand::Const(253)]) {
                scalar(d, 1)?;
                saved = Some(d);
            } else if inst_writes_scc(name) {
                return None;
            }
        }
        saved
    }

    pub(super) fn coupled_branches(&self, items: &[Region]) -> Option<(usize, Region)> {
        let (h, op, mut pair) = two_arms(items.first()?)?;
        if op == "s_cbranch_vccz" {
            same_zero(&self.cfg.blocks[h].insts)?;
        } else if op != "s_cbranch_scc0" {
            return None;
        }
        let mut yes = vec![Region::Block(pair[0])];
        let mut no = vec![Region::Block(pair[1])];
        let mut len = 1;
        for next in &items[1..] {
            let Some((join, "s_cbranch_scc0", arms)) = two_arms(next) else {
                break;
            };
            let Some(d) = self.saved_condition(pair[0]) else {
                break;
            };
            if self.saved_condition(pair[1]) != Some(d) {
                break;
            }
            if !pair
                .iter()
                .all(|&b| matches!(self.cfg.blocks[b].term,Terminator::Jump(t) if t==join))
            {
                break;
            }
            let mut cmp = false;
            for i in &self.cfg.blocks[join].insts {
                let name = i.name()?;
                match i.fields(true) {
                    Fields::Sop { dst: None, src, .. }
                        if name == "s_cmp_lg_i32" && src == [d, ZERO] =>
                    {
                        cmp = true
                    }
                    Fields::Sopp { .. } if name == "s_waitcnt" => (),
                    Fields::Valu(v)
                        if matches!(name, "v_fma_f32" | "v_fmac_f32" | "v_mul_f32")
                            && plain(&v)
                            && matches!(v.dst, Some(Operand::Vector { .. })) =>
                    {
                        ()
                    }
                    _ => return None,
                }
            }
            if !cmp {
                break;
            }
            yes.extend([Region::Block(join), Region::Block(arms[0])]);
            no.extend([Region::Block(join), Region::Block(arms[1])]);
            pair = arms;
            len += 1;
        }
        (len > 1).then(|| {
            (
                len,
                Region::If {
                    header: h,
                    cond_op: op,
                    then_body: Box::new(Region::Seq(yes)),
                    else_body: Some(Box::new(Region::Seq(no))),
                },
            )
        })
    }
}
