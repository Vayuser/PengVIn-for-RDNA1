use std::collections::HashMap;

use crate::gfx10::{Encoding, Fields, Instruction, Operand};

use super::builder::SpirvBuilder;
use super::cfg::{Cfg, Region};
use super::ops::*;
use super::pcrel::{self, CodeReads, Root};
use super::{ShaderOptions, ShaderStage, SpirvError};

pub(crate) const LAUNCH_BYTES: u32 = 16;
pub(crate) const TABLE_DWORD: u32 = 2;
pub(crate) const MESH_GROUPS_X: u32 = 65_535;
const LAUNCH_SGPR: u8 = 2;
const PAYLOAD_SGPR: u8 = 3;
const FIRST_GROUP_SGPR: u8 = 4;
const RING_SHIFT: u8 = 8;
const MESH_PAYLOAD_HIGH: u8 = 2;
const MESH_PAYLOAD_LOW: u8 = 3;
const PAYLOAD_SHIFT: u8 = 4;
const PAYLOAD_HIGH_BITS: u8 = 4;
const MAX_PAYLOAD_BYTES: u32 = 16_384;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Space {
    #[default]
    Memory,
    Payload,
    Launch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum User {
    Push(u32),
    Zero,
    Group,
}

pub(crate) fn amplification_user(sgpr: u8) -> User {
    match sgpr {
        0 | 1 => User::Push(TABLE_DWORD + u32::from(sgpr)),
        FIRST_GROUP_SGPR => User::Group,
        2 | 3 | 5..=7 => User::Zero,
        s => User::Push(u32::from(s)),
    }
}

pub(crate) fn fed_mesh(opts: &ShaderOptions) -> bool {
    opts.stage == ShaderStage::Mesh && opts.payload_bytes > 0
}

pub(crate) fn mesh_payload_dword(opts: &ShaderOptions, user: u8) -> bool {
    fed_mesh(opts) && matches!(user, MESH_PAYLOAD_HIGH | MESH_PAYLOAD_LOW)
}

pub(crate) struct Plan {
    pub program: Vec<u8>,
    pub code: CodeReads,
    pub spaces: HashMap<usize, Space>,
}

impl Plan {
    pub fn space(&self, offset: usize) -> Space {
        self.spaces.get(&offset).copied().unwrap_or_default()
    }
}

pub(crate) fn analyze(cfg: &Cfg, code: &[u8], opts: &ShaderOptions) -> Result<Plan, SpirvError> {
    let mut roots: Vec<(Root, Option<usize>)> = Vec::new();
    let mut spaces = Vec::new();
    let payload = opts.payload_bytes as usize;
    match opts.stage {
        ShaderStage::Amplification => {
            if opts.payload_bytes > MAX_PAYLOAD_BYTES {
                return Err(SpirvError::Lowering(format!(
                    "amplification payload of {} bytes is past the {MAX_PAYLOAD_BYTES} a task shader has",
                    opts.payload_bytes
                )));
            }
            roots.push((
                Root::Launch {
                    sgpr: LAUNCH_SGPR,
                    shift: RING_SHIFT,
                },
                Some(LAUNCH_BYTES as usize),
            ));
            spaces.push(Space::Launch);
            roots.push((
                Root::Shifted {
                    sgpr: PAYLOAD_SGPR,
                    shift: RING_SHIFT,
                },
                Some(payload),
            ));
            spaces.push(Space::Payload);
        }
        ShaderStage::Mesh if fed_mesh(opts) => {
            let first = if opts.ngg_es_verts != 0 { 8 } else { 0 };
            roots.push((
                Root::Split {
                    lo: first + MESH_PAYLOAD_LOW,
                    hi: first + MESH_PAYLOAD_HIGH,
                    shift: PAYLOAD_SHIFT,
                    bits: PAYLOAD_HIGH_BITS,
                },
                Some(payload),
            ));
            spaces.push(Space::Payload);
        }
        _ => {}
    }
    let ids = super::local_id_maxima(opts);
    let (code_reads, sites) = pcrel::analyze_with(
        cfg,
        code,
        opts.wave64,
        !(opts.harness.is_some()
            || opts.stage == ShaderStage::Pixel
            || opts.stage == ShaderStage::Compute
                && (opts.dispatch_threads || super::whole_waves(opts).is_some())),
        // A wave64 shares its VGPRs from the header's count on (lower.rs is_shared_vgpr).
        if opts.wave64 && opts.vgprs != 0 { opts.vgprs } else { 256 },
        // The local ids the program asks for, each at most its largest. The harness loads v0..v2
        // from the wave it is given, whatever they hold.
        if opts.stage == ShaderStage::Compute && !opts.dispatch_threads && opts.harness.is_none() {
            &ids[..((opts.compute_rsrc2 >> 11 & 3) as usize + 1).min(3)]
        } else {
            &[]
        },
        &roots,
    )?;
    let names: HashMap<usize, &Instruction> = cfg
        .blocks
        .iter()
        .flat_map(|b| b.insts.iter())
        .map(|i| (i.offset, i))
        .collect();
    let mut out = HashMap::new();
    for (offset, root) in sites {
        let space = spaces[usize::from(root)];
        let name = names.get(&offset).and_then(|i| i.name()).unwrap_or("");
        let writes = name.contains("_store") || name.contains("_atomic");
        if writes && opts.stage == ShaderStage::Mesh {
            return Err(SpirvError::CodeAddress {
                offset,
                reason: format!("{name} on the payload, which a mesh shader only reads"),
            });
        }
        if name.contains("_atomic") && (space == Space::Launch || name.ends_with("_x2")) {
            return Err(SpirvError::CodeAddress {
                offset,
                reason: format!("{name} on the amplification {space:?}"),
            });
        }
        out.insert(offset, space);
    }
    Ok(Plan {
        program: code.to_vec(),
        code: code_reads,
        spaces: out,
    })
}

#[derive(Debug, Default)]
pub(crate) struct Vars {
    pub meshlet: Option<super::exact::Meshlet>,
    pub triangle: Option<super::exact::TriangleLoad>,
    payload: Option<u32>,
    shared: Option<u32>,
    launch: Option<u32>,
    payload_bytes: u32,
    task: bool,
    threads: u32,
}

impl Vars {
    pub fn new(opts: &ShaderOptions) -> Self {
        Self {
            meshlet: None,
            triangle: None,
            payload: None,
            shared: None,
            launch: None,
            payload_bytes: opts.payload_bytes,
            task: opts.stage == ShaderStage::Amplification,
            threads: opts.workgroup_size.iter().map(|&t| t.max(1)).product(),
        }
    }

    fn payload_dwords(&self) -> u32 {
        self.payload_bytes.div_ceil(4)
    }

    fn global(b: &mut SpirvBuilder, slot: &mut Option<u32>, sc: u32, dwords: u32) -> u32 {
        if let Some(v) = *slot {
            return v;
        }
        let u32_ty = b.ty_u32();
        let arr = b.ty_array(u32_ty, dwords.max(1));
        let ptr = b.ty_ptr(sc, arr);
        let v = b.global_var(ptr, sc);
        b.add_interface_var(v);
        *slot = Some(v);
        v
    }

    fn payload(&mut self, b: &mut SpirvBuilder) -> u32 {
        let dwords = self.payload_dwords() + 1;
        Self::global(b, &mut self.payload, SC_TASK_PAYLOAD_WORKGROUP_EXT, dwords)
    }

    fn array(&mut self, b: &mut SpirvBuilder, space: Space) -> (u32, u32) {
        match space {
            Space::Launch => (
                Self::global(b, &mut self.launch, SC_WORKGROUP, LAUNCH_BYTES / 4),
                SC_WORKGROUP,
            ),
            _ if self.task => {
                let dwords = self.payload_dwords();
                (Self::global(b, &mut self.shared, SC_WORKGROUP, dwords), SC_WORKGROUP)
            }
            _ => (self.payload(b), SC_TASK_PAYLOAD_WORKGROUP_EXT),
        }
    }

    fn bytes(&self, space: Space) -> u32 {
        match space {
            Space::Launch => LAUNCH_BYTES,
            _ => self.payload_dwords() * 4,
        }
    }

    fn element(&mut self, b: &mut SpirvBuilder, space: Space, index: u32) -> u32 {
        let (var, sc) = self.array(b, space);
        let u32_ty = b.ty_u32();
        let last = b.const_u32((self.bytes(space) / 4).saturating_sub(1));
        let i = b.glsl(u32_ty, GLSL_U_MIN, &[index, last]);
        let ptr_ty = b.ty_ptr(sc, u32_ty);
        b.access_chain(ptr_ty, var, &[i])
    }

    fn payload_element(&mut self, b: &mut SpirvBuilder, index: u32) -> u32 {
        let var = self.payload(b);
        let u32_ty = b.ty_u32();
        let ptr_ty = b.ty_ptr(SC_TASK_PAYLOAD_WORKGROUP_EXT, u32_ty);
        b.access_chain(ptr_ty, var, &[index])
    }

    fn offset(&self, b: &mut SpirvBuilder, space: Space, addr: u32, bytes: u32) -> (u32, u32) {
        let u32_ty = b.ty_u32();
        let bool_ty = b.ty_bool();
        let inside = match self.bytes(space).checked_sub(bytes) {
            Some(last) => {
                let last = b.const_u64(u64::from(last));
                b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[addr, last])
            }
            None => b.const_bool(false),
        };
        let off = b.emit_res(OP_U_CONVERT, u32_ty, &[addr]);
        (off, inside)
    }

    pub fn pointer(&mut self, b: &mut SpirvBuilder, space: Space, addr: u32) -> u32 {
        let u32_ty = b.ty_u32();
        let off = b.emit_res(OP_U_CONVERT, u32_ty, &[addr]);
        let two = b.const_u32(2);
        let index = b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[off, two]);
        self.element(b, space, index)
    }

    pub fn load(&mut self, b: &mut SpirvBuilder, space: Space, addr: u32, bytes: u32, scalar: bool) -> u32 {
        let u32_ty = b.ty_u32();
        let bool_ty = b.ty_bool();
        let zero = b.const_u32(0);
        let (off, inside) = self.offset(b, space, addr, bytes);
        let off = if scalar {
            let dword = b.const_u32(!3);
            b.emit_res(OP_BITWISE_AND, u32_ty, &[off, dword])
        } else {
            off
        };
        let two = b.const_u32(2);
        let three = b.const_u32(3);
        let one = b.const_u32(1);
        let c32 = b.const_u32(32);
        let index = b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[off, two]);
        let lo_ptr = self.element(b, space, index);
        let lo = b.load(u32_ty, lo_ptr);
        let value = if scalar {
            lo
        } else {
            let byte = b.emit_res(OP_BITWISE_AND, u32_ty, &[off, three]);
            let sh = b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[byte, three]);
            let next = b.emit_res(OP_I_ADD, u32_ty, &[index, one]);
            let hi_ptr = self.element(b, space, next);
            let hi = b.load(u32_ty, hi_ptr);
            let lo_part = b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[lo, sh]);
            let back = b.emit_res(OP_I_SUB, u32_ty, &[c32, sh]);
            let hi_part = b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[hi, back]);
            let joined = b.emit_res(OP_BITWISE_OR, u32_ty, &[lo_part, hi_part]);
            let whole = b.emit_res(OP_I_EQUAL, bool_ty, &[byte, zero]);
            b.select(u32_ty, whole, lo, joined)
        };
        let value = if bytes < 4 {
            let mask = b.const_u32((1u32 << (8 * bytes)) - 1);
            b.emit_res(OP_BITWISE_AND, u32_ty, &[value, mask])
        } else {
            value
        };
        b.select(u32_ty, inside, value, zero)
    }

    pub fn store(&mut self, b: &mut SpirvBuilder, space: Space, addr: u32, bytes: u32, value: u32) {
        let u32_ty = b.ty_u32();
        let u64_ty = b.ty_u64();
        let bool_ty = b.ty_bool();
        let zero = b.const_u32(0);
        let (off, inside) = self.offset(b, space, addr, bytes);
        let then_lbl = b.alloc_id();
        let merge_lbl = b.alloc_id();
        b.selection_merge(merge_lbl);
        b.branch_cond(inside, then_lbl, merge_lbl);
        b.label(then_lbl);
        let two = b.const_u32(2);
        let three = b.const_u32(3);
        let one = b.const_u32(1);
        let index = b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[off, two]);
        let byte = b.emit_res(OP_BITWISE_AND, u32_ty, &[off, three]);
        let sh = b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[byte, three]);
        let sh64 = b.emit_res(OP_U_CONVERT, u64_ty, &[sh]);
        let width = b.const_u64(if bytes >= 4 { u64::from(u32::MAX) } else { (1u64 << (8 * bytes)) - 1 });
        let mask = b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[width, sh64]);
        let wide = b.emit_res(OP_U_CONVERT, u64_ty, &[value]);
        let wide = b.emit_res(OP_BITWISE_AND, u64_ty, &[wide, width]);
        let bits = b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[wide, sh64]);
        let c32 = b.const_u64(32);
        let parts = [
            (index, b.emit_res(OP_U_CONVERT, u32_ty, &[mask]), b.emit_res(OP_U_CONVERT, u32_ty, &[bits])),
            {
                let next = b.emit_res(OP_I_ADD, u32_ty, &[index, one]);
                let m = b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[mask, c32]);
                let v = b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[bits, c32]);
                (next, b.emit_res(OP_U_CONVERT, u32_ty, &[m]), b.emit_res(OP_U_CONVERT, u32_ty, &[v]))
            },
        ];
        let all = b.const_u32(u32::MAX);
        let scope = b.const_u32(SCOPE_WORKGROUP);
        let sem = b.const_u32(MEM_SEM_NONE);
        for (at, m, v) in parts {
            let ptr = self.element(b, space, at);
            let plain = b.emit_res(OP_I_EQUAL, bool_ty, &[m, all]);
            let used = b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[m, zero]);
            let store_lbl = b.alloc_id();
            let rest_lbl = b.alloc_id();
            let rmw_lbl = b.alloc_id();
            let done = b.alloc_id();
            b.selection_merge(done);
            b.branch_cond(plain, store_lbl, rest_lbl);
            b.label(store_lbl);
            b.store(ptr, v);
            b.branch(done);
            b.label(rest_lbl);
            let inner = b.alloc_id();
            b.selection_merge(inner);
            b.branch_cond(used, rmw_lbl, inner);
            b.label(rmw_lbl);
            let keep = b.emit_res(OP_NOT, u32_ty, &[m]);
            b.emit_res(OP_ATOMIC_AND, u32_ty, &[ptr, scope, sem, keep]);
            b.emit_res(OP_ATOMIC_OR, u32_ty, &[ptr, scope, sem, v]);
            b.branch(inner);
            b.label(inner);
            b.branch(done);
            b.label(done);
        }
        b.branch(merge_lbl);
        b.label(merge_lbl);
    }

    fn barrier(b: &mut SpirvBuilder) {
        let wg = b.const_u32(SCOPE_WORKGROUP);
        let sem = b.const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
        b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem]);
    }

    fn leader(b: &mut SpirvBuilder, lane: u32, body: impl FnOnce(&mut SpirvBuilder)) {
        let bool_ty = b.ty_bool();
        let zero = b.const_u32(0);
        let first = b.emit_res(OP_I_EQUAL, bool_ty, &[lane, zero]);
        let then_lbl = b.alloc_id();
        let merge_lbl = b.alloc_id();
        b.selection_merge(merge_lbl);
        b.branch_cond(first, then_lbl, merge_lbl);
        b.label(then_lbl);
        body(b);
        b.branch(merge_lbl);
        b.label(merge_lbl);
    }

    pub fn prologue(&mut self, b: &mut SpirvBuilder, lane: u32) {
        let zero = b.const_u32(0);
        let mut slots = Vec::new();
        for k in 0..LAUNCH_BYTES / 4 {
            let at = b.const_u32(k);
            slots.push(self.element(b, Space::Launch, at));
        }
        Self::leader(b, lane, |b| {
            for p in slots {
                b.store(p, zero);
            }
        });
        Self::barrier(b);
    }

    pub fn epilogue(&mut self, b: &mut SpirvBuilder, lane: u32) {
        let u32_ty = b.ty_u32();
        let bool_ty = b.ty_bool();
        Self::barrier(b);
        let zero = b.const_u32(0);
        let count_ptr = self.element(b, Space::Launch, zero);
        let count = b.load(u32_ty, count_ptr);
        let dwords = self.payload_dwords();
        if dwords > 0 {
            let (shared, _) = self.array(b, Space::Payload);
            let ptr_ty = b.ty_ptr(SC_WORKGROUP, u32_ty);
            let step = b.const_u32(self.threads);
            let end = b.const_u32(dwords);
            let pre = b.alloc_id();
            let header = b.alloc_id();
            let body = b.alloc_id();
            let cont = b.alloc_id();
            let merge = b.alloc_id();
            let i = b.alloc_id();
            let next = b.alloc_id();
            b.branch(pre);
            b.label(pre);
            b.branch(header);
            b.label(header);
            b.emit(OP_PHI, &[u32_ty, i, lane, pre, next, cont]);
            let more = b.emit_res(OP_U_LESS_THAN, bool_ty, &[i, end]);
            b.loop_merge(merge, cont);
            b.branch_cond(more, body, merge);
            b.label(body);
            let from = b.access_chain(ptr_ty, shared, &[i]);
            let v = b.load(u32_ty, from);
            let to = self.payload_element(b, i);
            b.store(to, v);
            b.branch(cont);
            b.label(cont);
            b.emit(OP_I_ADD, &[u32_ty, next, i, step]);
            b.branch(header);
            b.label(merge);
        }
        let hidden_at = b.const_u32(dwords);
        let hidden = self.payload_element(b, hidden_at);
        Self::leader(b, lane, |b| b.store(hidden, count));
        let max_x = b.const_u32(MESH_GROUPS_X);
        let x = b.glsl(u32_ty, GLSL_U_MIN, &[count, max_x]);
        let round = b.const_u32(MESH_GROUPS_X - 1);
        let up = b.emit_res(OP_I_ADD, u32_ty, &[count, round]);
        let y = b.emit_res(OP_U_DIV, u32_ty, &[up, max_x]);
        let one = b.const_u32(1);
        let payload = self.payload(b);
        b.emit(OP_EMIT_MESH_TASKS_EXT, &[x, y, one, payload]);
    }

    pub fn launched(&mut self, b: &mut SpirvBuilder) -> u32 {
        let u32_ty = b.ty_u32();
        let at = b.const_u32(self.payload_dwords());
        let hidden = self.payload_element(b, at);
        b.load(u32_ty, hidden)
    }
}

fn exec_move(inst: &Instruction, source: u8) -> bool {
    let Fields::Sop {
        dst: Some(Operand::Scalar { code: 126, .. }),
        src,
        ..
    } = inst.fields(true)
    else {
        return false;
    };
    inst.name() == Some("s_mov_b64") && src == [Operand::Const(source)]
}

fn zero_addr(inst: &Instruction) -> Option<Operand> {
    let Fields::Valu(v) = inst.fields(true) else {
        return None;
    };
    (inst.name()? == "v_mov_b32"
        && inst.encoding == Encoding::Vop1
        && inst.words.len() == 1
        && v.src == [Operand::Const(128)])
    .then_some(v.dst?)
}

fn group_broadcast<'a>(cfg: &'a Cfg, item: &Region) -> Option<&'a [Instruction]> {
    let Region::If {
        header: 0,
        cond_op: "s_cbranch_scc1",
        then_body,
        else_body: Some(other),
    } = item
    else {
        return None;
    };
    let (Region::Block(r), Region::Block(w)) = (&**then_body, &**other) else {
        return None;
    };
    let mut header = cfg.blocks[0]
        .insts
        .iter()
        .filter(|i| !matches!(i.name(), Some("v_nop" | "s_inst_prefetch")));
    if !exec_move(header.next()?, 129) {
        return None;
    }
    let mut test = header.next()?;
    if test.name()? == "s_mov_b64"
        && matches!(
            test.fields(true),
            Fields::Sop {
                dst: Some(Operand::Scalar { code: 4..=104, .. }),
                ..
            }
        )
    {
        test = header.next()?;
    }
    let Fields::Sop {
        dst: Some(Operand::Scalar { code: 0..=105, .. }),
        src,
        ..
    } = test.fields(true)
    else {
        return None;
    };
    if header.next().is_some()
        || test.name()? != "s_and_b32"
        || !matches!(
            src.as_slice(),
            [
                Operand::Scalar { code: 3, .. },
                Operand::Literal(0x0f000000)
            ]
        )
    {
        return None;
    }
    let writer = cfg.blocks[*w].insts.as_slice();
    let [shift, zero, store, wait, release] = writer else {
        return None;
    };
    let [acquire, addr, load] = cfg.blocks[*r].insts.as_slice() else {
        return None;
    };
    let id = Operand::Vector { reg: 5, dwords: 1 };
    let base = zero_addr(zero)?;
    let Fields::Ds {
        addr: Some(write_addr),
        data,
        offset0: 8,
        offset1: 0,
        gds: false,
        ..
    } = store.fields(true)
    else {
        return None;
    };
    let Fields::Ds {
        addr: Some(read_addr),
        dst: Some(dst),
        offset0: 8,
        offset1: 0,
        gds: false,
        ..
    } = load.fields(true)
    else {
        return None;
    };
    if write_addr != base
        || read_addr != base
        || data != [id]
        || dst != id
        || base == id
        || zero_addr(addr)? != base
        || shift.name()? != "v_lshrrev_b32"
        || shift.encoding != Encoding::Vop2
        || shift.words.len() != 1
        || !matches!(shift.fields(true), Fields::Valu(v) if v.dst == Some(id) && v.src == [Operand::Const(135), id])
        || wait.name()? != "s_waitcnt_depctr"
        || release.name()? != "s_barrier"
        || acquire.name()? != "s_barrier"
        || store.name()? != "ds_write_b32"
        || load.name()? != "ds_read_b32"
    {
        return None;
    }
    for block in &cfg.blocks {
        if block.id == *w || block.id == *r {
            continue;
        }
        let mut known_zero = None;
        for inst in &block.insts {
            let op = inst.name()?;
            if op.contains("store")
                || op.contains("atomic")
                || op.contains("movrel")
                || op.contains("gpr_idx")
            {
                return None;
            }
            match inst.encoding {
                Encoding::Ds => {
                    let Fields::Ds {
                        addr: Some(a),
                        dst,
                        offset0: 0 | 4,
                        offset1: 0,
                        gds: false,
                        ..
                    } = inst.fields(true)
                    else {
                        return None;
                    };
                    if op == "ds_write_b32" {
                        continue;
                    }
                    if op != "ds_read_b32" || Some(a) != known_zero {
                        return None;
                    }
                    if dst == known_zero {
                        known_zero = None;
                    }
                    continue;
                }
                Encoding::Flat => return None,
                Encoding::Mubuf | Encoding::Mtbuf | Encoding::Global
                    if matches!(
                        inst.fields(true),
                        Fields::Buffer { lds: true, .. } | Fields::Flat { lds: true, .. }
                    ) =>
                {
                    return None;
                }
                _ => (),
            }
            if matches!(
                inst.encoding,
                Encoding::Vop1 | Encoding::Vop2 | Encoding::Vop3 | Encoding::Vop3p | Encoding::Vopc
            ) && matches!(inst.fields(true), Fields::Valu(v) if v.src.contains(&Operand::Const(254)))
            {
                return None;
            }
            known_zero = if op == "v_mov_b32" {
                zero_addr(inst)
            } else {
                None
            };
        }
    }
    Some(&writer[..2])
}

pub(crate) struct MeshPlan<'a> {
    pub counts: Option<super::exact::Counts>,
    pub group: Option<&'a [Instruction]>,
    pub exports: [ExportGuard<'a>; 2],
}

pub(crate) fn mesh_plan<'a>(
    cfg: &'a Cfg,
    items: &[Region],
    opts: &ShaderOptions,
) -> Option<MeshPlan<'a>> {
    if cfg.uses_dynamic_vgprs
        || opts.vgprs != 0 && cfg.max_vgpr > opts.vgprs
        || opts.workgroup_size != [128, 1, 1]
        || opts.lds_bytes.min(opts.target.lds_limits.mesh) < 12
    {
        return None;
    }
    let group = group_broadcast(cfg, items.first()?);
    let exports = mesh_exports(cfg, items)?;
    let counts = group.and_then(|_| super::exact::counts(cfg, items, opts, &exports));
    Some(MeshPlan { group, exports, counts })
}

pub(crate) struct ExportGuard<'a> {
    pub count: Operand,
    pub lane: Operand,
    pub body: &'a [Instruction],
}

fn mesh_exports<'a>(cfg: &'a Cfg, seq: &[Region]) -> Option<[ExportGuard<'a>; 2]> {
    let [.., vertices, primitives, Region::End(end)] = seq else {
        return None;
    };
    if !cfg.blocks[*end].insts.is_empty() {
        return None;
    }
    let local = |op: &Operand| match *op {
        Operand::Scalar { code, .. } => code <= 105,
        Operand::Vector { .. } => true,
        Operand::Const(c) => c <= 248,
        Operand::Literal(_) => true,
        _ => false,
    };
    let guard = |item: &Region, prim: bool| {
        let Region::If {
            header,
            cond_op: "s_cbranch_execz",
            then_body,
            else_body: Some(body),
        } = item
        else {
            return None;
        };
        let Region::Block(id) = **body else {
            return None;
        };
        if !matches!(**then_body, Region::Seq(ref arms) if arms.is_empty()) {
            return None;
        }
        let (cmp, lead) = cfg.blocks[*header].insts.split_last()?;
        if prim {
            let mut setup = lead.iter().filter(|i| i.name() != Some("s_waitcnt"));
            if !exec_move(setup.next()?, 193) || setup.next().is_some() {
                return None;
            }
        } else if !lead.is_empty() {
            return None;
        }
        let Fields::Valu(v) = cmp.fields(true) else {
            return None;
        };
        let &[
            count @ Operand::Scalar { code: 0..=105, .. },
            lane @ Operand::Vector { .. },
        ] = v.src.as_slice()
        else {
            return None;
        };
        if cmp.words.len() != 1 || cmp.name()? != "v_cmpx_gt_i32" || cmp.encoding != Encoding::Vopc
        {
            return None;
        }
        let body = cfg.blocks[id].insts.as_slice();
        for inst in body {
            match inst.fields(true) {
                Fields::Sopp { .. } if inst.name()? == "s_waitcnt" => (),
                Fields::Valu(v)
                    if !prim
                        && inst.name()? == "v_mov_b32"
                        && inst.encoding == Encoding::Vop1
                        && v.dpp.is_none()
                        && v.src.iter().all(local) =>
                {
                    ()
                }
                Fields::Exp {
                    target: 12..=14 | 32..=63,
                    ..
                } if !prim => (),
                Fields::Exp { target: 20, .. } if prim => (),
                Fields::Sop {
                    dst: Some(Operand::Scalar { code: 0..=105, .. }),
                    src,
                    ..
                } if prim && inst.name()? == "s_add_u32" && src.iter().all(local) => (),
                Fields::Valu(v)
                    if prim
                        && matches!(inst.name()?, "v_min_u32" | "v_lshl_or_b32")
                        && v.dpp.is_none()
                        && v.src.iter().all(local)
                        && matches!(v.dst, Some(Operand::Vector { .. })) =>
                {
                    ()
                }
                _ => return None,
            }
        }
        Some(ExportGuard { count, lane, body })
    };
    Some([guard(vertices, false)?, guard(primitives, true)?])
}
