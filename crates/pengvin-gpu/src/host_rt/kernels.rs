//! SPIR-V 1.5 (`PhysicalStorageBuffer64` + push constants) compute kernels for `host_rt`, assembled without a shader compiler.

use pengvin_probe::Mutex;

use crate::vk::context::VkContext;
use crate::vk::ffi::*;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DecodeQuant24Args {
    pub src_vb: u64,
    pub dst_vb: u64,
    pub vertex_count: u32,
    pub src_stride: u32,
}
const _: () = assert!(size_of::<DecodeQuant24Args>() == 24);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DecodeMeshletIbArgs {
    pub src_ib: u64,
    pub dst_ib: u64,
    pub tri_count: u32,
    pub vertex_count: u32,
    pub flip_winding: u32,
    pub _pad: u32,
}
const _: () = assert!(size_of::<DecodeMeshletIbArgs>() == 32);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RemapInstancesArgs {
    pub src_va: u64,
    pub dst_va: u64,
    pub table_va: u64,
    pub stats_va: u64,
    pub num_instances: u32,
    pub table_mask: u32,
    /// Non-zero: unmapped valid BLAS VAs pass through (in-place host structure); zero: they are zeroed as misses.
    pub passthrough_unmapped: u32,
    pub _pad: u32,
}
const _: () = assert!(size_of::<RemapInstancesArgs>() == 48);

pub const REMAP_STAT_RESOLVED: usize = 0;
pub const REMAP_STAT_MISSES: usize = 1;
pub const REMAP_STAT_SANITIZED: usize = 2;
/// Misses whose mask is non-zero: a structure the title names for its rays that is not built (never built, failed, or freed).
pub const REMAP_STAT_MISSING: usize = 3;
pub const REMAP_STAT_FIRST_INDEX: usize = 4;
pub const REMAP_STAT_FIRST_BLAS_LO: usize = 5;
pub const REMAP_STAT_FIRST_BLAS_HI: usize = 6;
pub const REMAP_STAT_LEFT_NAMED: usize = 7;
pub const REMAP_STATS_WORDS: usize = 8;
/// Bit 0 of a row's host address marks a structure left behind; host addresses are 256-byte aligned and the pass clears it.
pub const REMAP_ROW_LEFT: u64 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RemapStats {
    pub resolved: u32,
    pub misses: u32,
    pub sanitized: u32,
    pub missing: u32,
    pub first_missing: Option<(u32, u64)>,
    pub left_named: u32,
}

impl RemapStats {
    pub fn from_words(w: &[u32; REMAP_STATS_WORDS]) -> Self {
        let missing = w[REMAP_STAT_MISSING];
        Self {
            resolved: w[REMAP_STAT_RESOLVED],
            misses: w[REMAP_STAT_MISSES],
            sanitized: w[REMAP_STAT_SANITIZED],
            missing,
            first_missing: (missing != 0).then(|| {
                (
                    w[REMAP_STAT_FIRST_INDEX],
                    u64::from(w[REMAP_STAT_FIRST_BLAS_LO])
                        | (u64::from(w[REMAP_STAT_FIRST_BLAS_HI]) << 32),
                )
            }),
            left_named: w[REMAP_STAT_LEFT_NAMED],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CopyDwordsArgs {
    pub src_va: u64,
    pub dst_va: u64,
    pub count: u32,
    pub _pad: u32,
}
const _: () = assert!(size_of::<CopyDwordsArgs>() == 24);

const MAGIC: u32 = 0x0723_0203;
const VERSION_1_5: u32 = 0x0001_0500;

const CAP_SHADER: u32 = 1;
const CAP_INT64: u32 = 11;
const CAP_INT16: u32 = 22;
const CAP_STORAGE_BUFFER_16BIT_ACCESS: u32 = 4433;
const CAP_PHYSICAL_STORAGE_BUFFER_ADDRESSES: u32 = 5347;

const ADDR_PHYSICAL_STORAGE_BUFFER_64: u32 = 5348;
const MEM_GLSL450: u32 = 1;
const EXEC_GL_COMPUTE: u32 = 5;
const EXEC_MODE_LOCAL_SIZE: u32 = 17;

const SC_INPUT: u32 = 1;
const SC_FUNCTION: u32 = 7;
const SC_PUSH_CONSTANT: u32 = 9;
const SC_PHYSICAL_STORAGE_BUFFER: u32 = 5349;

const DEC_BLOCK: u32 = 2;
const DEC_BUILTIN: u32 = 11;
const DEC_OFFSET: u32 = 35;
const BUILTIN_GLOBAL_INVOCATION_ID: u32 = 28;
const MEM_ACCESS_ALIGNED: u32 = 2;
const SCOPE_DEVICE: u32 = 1;
const SEMANTICS_NONE: u32 = 0;

const OP_MEMORY_MODEL: u16 = 14;
const OP_ENTRY_POINT: u16 = 15;
const OP_EXECUTION_MODE: u16 = 16;
const OP_CAPABILITY: u16 = 17;
const OP_TYPE_VOID: u16 = 19;
const OP_TYPE_BOOL: u16 = 20;
const OP_TYPE_INT: u16 = 21;
const OP_TYPE_FLOAT: u16 = 22;
const OP_TYPE_VECTOR: u16 = 23;
const OP_TYPE_STRUCT: u16 = 30;
const OP_TYPE_POINTER: u16 = 32;
const OP_TYPE_FUNCTION: u16 = 33;
const OP_CONSTANT: u16 = 43;
const OP_FUNCTION: u16 = 54;
const OP_FUNCTION_END: u16 = 56;
const OP_VARIABLE: u16 = 59;
const OP_LOAD: u16 = 61;
const OP_STORE: u16 = 62;
const OP_ACCESS_CHAIN: u16 = 65;
const OP_DECORATE: u16 = 71;
const OP_MEMBER_DECORATE: u16 = 72;
const OP_COMPOSITE_EXTRACT: u16 = 81;
const OP_CONVERT_UTOF: u16 = 112;
const OP_UCONVERT: u16 = 113;
const OP_CONVERT_UTOPTR: u16 = 120;
const OP_BITCAST: u16 = 124;
const OP_IADD: u16 = 128;
const OP_FADD: u16 = 129;
const OP_ISUB: u16 = 130;
const OP_FSUB: u16 = 131;
const OP_IMUL: u16 = 132;
const OP_FMUL: u16 = 133;
const OP_LOGICAL_AND: u16 = 167;
const OP_SELECT: u16 = 169;
const OP_IEQUAL: u16 = 170;
const OP_INOT_EQUAL: u16 = 171;
const OP_ULESS_THAN: u16 = 176;
const OP_SHIFT_RIGHT_LOGICAL: u16 = 194;
const OP_SHIFT_LEFT_LOGICAL: u16 = 196;
const OP_BITWISE_OR: u16 = 197;
const OP_BITWISE_XOR: u16 = 198;
const OP_BITWISE_AND: u16 = 199;
const OP_ATOMIC_IADD: u16 = 234;
const OP_LOOP_MERGE: u16 = 246;
const OP_SELECTION_MERGE: u16 = 247;
const OP_LABEL: u16 = 248;
const OP_BRANCH: u16 = 249;
const OP_BRANCH_CONDITIONAL: u16 = 250;
const OP_RETURN: u16 = 253;

struct Spv {
    next_id: u32,
    caps: Vec<u32>,
    entry_and_modes: Vec<u32>,
    annotations: Vec<u32>,
    types_globals: Vec<u32>,
    code: Vec<u32>,
}

impl Spv {
    fn new() -> Self {
        Self {
            next_id: 1,
            caps: Vec::new(),
            entry_and_modes: Vec::new(),
            annotations: Vec::new(),
            types_globals: Vec::new(),
            code: Vec::new(),
        }
    }

    fn id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn emit(buf: &mut Vec<u32>, op: u16, words: &[u32]) {
        buf.push((((words.len() + 1) as u32) << 16) | u32::from(op));
        buf.extend_from_slice(words);
    }

    fn cap(&mut self, cap: u32) {
        Self::emit(&mut self.caps, OP_CAPABILITY, &[cap]);
    }

    fn memory_model(&mut self, addr: u32, mem: u32) {
        Self::emit(&mut self.entry_and_modes, OP_MEMORY_MODEL, &[addr, mem]);
    }

    fn entry_point_main(&mut self, func: u32, interfaces: &[u32]) {
        let mut w = vec![EXEC_GL_COMPUTE, func, 0x6E69_616D, 0];
        w.extend_from_slice(interfaces);
        Self::emit(&mut self.entry_and_modes, OP_ENTRY_POINT, &w);
    }

    fn local_size(&mut self, func: u32, x: u32) {
        Self::emit(
            &mut self.entry_and_modes,
            OP_EXECUTION_MODE,
            &[func, EXEC_MODE_LOCAL_SIZE, x, 1, 1],
        );
    }

    fn decorate(&mut self, target: u32, dec: u32, extra: &[u32]) {
        let mut w = vec![target, dec];
        w.extend_from_slice(extra);
        Self::emit(&mut self.annotations, OP_DECORATE, &w);
    }

    fn member_decorate(&mut self, target: u32, member: u32, dec: u32, extra: &[u32]) {
        let mut w = vec![target, member, dec];
        w.extend_from_slice(extra);
        Self::emit(&mut self.annotations, OP_MEMBER_DECORATE, &w);
    }

    fn ty_void(&mut self) -> u32 {
        let id = self.id();
        Self::emit(&mut self.types_globals, OP_TYPE_VOID, &[id]);
        id
    }

    fn ty_bool(&mut self) -> u32 {
        let id = self.id();
        Self::emit(&mut self.types_globals, OP_TYPE_BOOL, &[id]);
        id
    }

    fn ty_uint(&mut self, width: u32) -> u32 {
        let id = self.id();
        Self::emit(&mut self.types_globals, OP_TYPE_INT, &[id, width, 0]);
        id
    }

    fn ty_float(&mut self, width: u32) -> u32 {
        let id = self.id();
        Self::emit(&mut self.types_globals, OP_TYPE_FLOAT, &[id, width]);
        id
    }

    fn ty_vec(&mut self, elem: u32, count: u32) -> u32 {
        let id = self.id();
        Self::emit(&mut self.types_globals, OP_TYPE_VECTOR, &[id, elem, count]);
        id
    }

    fn ty_struct(&mut self, members: &[u32]) -> u32 {
        let id = self.id();
        let mut w = vec![id];
        w.extend_from_slice(members);
        Self::emit(&mut self.types_globals, OP_TYPE_STRUCT, &w);
        id
    }

    fn ty_ptr(&mut self, sc: u32, pointee: u32) -> u32 {
        let id = self.id();
        Self::emit(&mut self.types_globals, OP_TYPE_POINTER, &[id, sc, pointee]);
        id
    }

    fn ty_fn(&mut self, ret: u32) -> u32 {
        let id = self.id();
        Self::emit(&mut self.types_globals, OP_TYPE_FUNCTION, &[id, ret]);
        id
    }

    fn const_u32(&mut self, ty: u32, v: u32) -> u32 {
        let id = self.id();
        Self::emit(&mut self.types_globals, OP_CONSTANT, &[ty, id, v]);
        id
    }

    fn const_u64(&mut self, ty: u32, v: u64) -> u32 {
        let id = self.id();
        Self::emit(
            &mut self.types_globals,
            OP_CONSTANT,
            &[ty, id, v as u32, (v >> 32) as u32],
        );
        id
    }

    fn global_var(&mut self, ptr_ty: u32, sc: u32) -> u32 {
        let id = self.id();
        Self::emit(&mut self.types_globals, OP_VARIABLE, &[ptr_ty, id, sc]);
        id
    }

    fn inst(&mut self, op: u16, words: &[u32]) {
        Self::emit(&mut self.code, op, words);
    }

    fn op_res(&mut self, op: u16, ty: u32, operands: &[u32]) -> u32 {
        let id = self.id();
        let mut w = Vec::with_capacity(operands.len() + 2);
        w.push(ty);
        w.push(id);
        w.extend_from_slice(operands);
        Self::emit(&mut self.code, op, &w);
        id
    }

    fn finish(self) -> Vec<u32> {
        let mut out = Vec::with_capacity(
            5 + self.caps.len()
                + self.entry_and_modes.len()
                + self.annotations.len()
                + self.types_globals.len()
                + self.code.len(),
        );
        out.extend_from_slice(&[MAGIC, VERSION_1_5, 0, self.next_id, 0]);
        out.extend_from_slice(&self.caps);
        out.extend_from_slice(&self.entry_and_modes);
        out.extend_from_slice(&self.annotations);
        out.extend_from_slice(&self.types_globals);
        out.extend_from_slice(&self.code);
        out
    }
}

struct K {
    b: Spv,
    t_void: u32,
    t_bool: u32,
    t_u32: u32,
    t_u64: u32,
    t_f32: u32,
    t_uvec3: u32,
    t_fn: u32,
    p_pc_u32: u32,
    p_pc_u64: u32,
    p_mem_u32: u32,
    p_fn_u32: u32,
    args: u32,
    fields: Vec<(u32, bool)>,
    gid: u32,
    main: u32,
}

impl K {
    fn new(fields: &[bool], local: u32) -> Self {
        let mut b = Spv::new();
        b.cap(CAP_SHADER);
        b.cap(CAP_INT64);
        b.cap(CAP_PHYSICAL_STORAGE_BUFFER_ADDRESSES);
        b.memory_model(ADDR_PHYSICAL_STORAGE_BUFFER_64, MEM_GLSL450);

        let t_void = b.ty_void();
        let t_bool = b.ty_bool();
        let t_u32 = b.ty_uint(32);
        let t_u64 = b.ty_uint(64);
        let t_f32 = b.ty_float(32);
        let t_uvec3 = b.ty_vec(t_u32, 3);
        let t_fn = b.ty_fn(t_void);

        let member_tys: Vec<u32> = fields
            .iter()
            .map(|&w| if w { t_u64 } else { t_u32 })
            .collect();
        let t_block = b.ty_struct(&member_tys);
        b.decorate(t_block, DEC_BLOCK, &[]);
        let mut off = 0u32;
        for (k, &wide) in fields.iter().enumerate() {
            b.member_decorate(t_block, k as u32, DEC_OFFSET, &[off]);
            off += if wide { 8 } else { 4 };
        }
        let p_block = b.ty_ptr(SC_PUSH_CONSTANT, t_block);
        let p_pc_u32 = b.ty_ptr(SC_PUSH_CONSTANT, t_u32);
        let p_pc_u64 = b.ty_ptr(SC_PUSH_CONSTANT, t_u64);
        let p_mem_u32 = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_u32);
        let p_fn_u32 = b.ty_ptr(SC_FUNCTION, t_u32);
        let p_in_uvec3 = b.ty_ptr(SC_INPUT, t_uvec3);

        let args = b.global_var(p_block, SC_PUSH_CONSTANT);
        let gid = b.global_var(p_in_uvec3, SC_INPUT);
        b.decorate(gid, DEC_BUILTIN, &[BUILTIN_GLOBAL_INVOCATION_ID]);

        let fields = fields
            .iter()
            .enumerate()
            .map(|(k, &w)| (b.const_u32(t_u32, k as u32), w))
            .collect();
        let main = b.id();
        b.entry_point_main(main, &[args, gid]);
        b.local_size(main, local);
        Self {
            b,
            t_void,
            t_bool,
            t_u32,
            t_u64,
            t_f32,
            t_uvec3,
            t_fn,
            p_pc_u32,
            p_pc_u64,
            p_mem_u32,
            p_fn_u32,
            args,
            fields,
            gid,
            main,
        }
    }

    fn begin(&mut self) {
        let entry = self.b.id();
        self.b
            .inst(OP_FUNCTION, &[self.t_void, self.main, 0, self.t_fn]);
        self.b.inst(OP_LABEL, &[entry]);
    }

    fn end(mut self) -> Vec<u32> {
        self.b.inst(OP_RETURN, &[]);
        self.b.inst(OP_FUNCTION_END, &[]);
        self.b.finish()
    }

    fn arg(&mut self, n: usize) -> u32 {
        let (idx, wide) = self.fields[n];
        let (ptr, ty) = if wide {
            (self.p_pc_u64, self.t_u64)
        } else {
            (self.p_pc_u32, self.t_u32)
        };
        let at = self.b.op_res(OP_ACCESS_CHAIN, ptr, &[self.args, idx]);
        self.b.op_res(OP_LOAD, ty, &[at])
    }

    fn decode_args<const N: usize>(&mut self, batched: bool, fields: [bool; N]) -> [u32; N] {
        if !batched {
            return std::array::from_fn(|i| self.arg(i));
        }
        let table = self.arg(0);
        let gid = self.op(OP_LOAD, self.t_uvec3, &[self.gid]);
        let row = self.op(OP_COMPOSITE_EXTRACT, self.t_u32, &[gid, 1]);
        let stride = fields.iter().map(|&wide| if wide { 8 } else { 4 }).sum();
        let mut at = self.offset(table, row, stride);
        let ptr = self.b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, self.t_u64);
        fields.map(|wide| {
            let value = if wide {
                let p = self.op(OP_CONVERT_UTOPTR, ptr, &[at]);
                self.op(OP_LOAD, self.t_u64, &[p, MEM_ACCESS_ALIGNED, 8])
            } else {
                self.load32(at)
            };
            let bytes = self.u64c(if wide { 8 } else { 4 });
            at = self.add64(at, bytes);
            value
        })
    }

    fn invocation(&mut self) -> u32 {
        let v = self.b.op_res(OP_LOAD, self.t_uvec3, &[self.gid]);
        self.b.op_res(OP_COMPOSITE_EXTRACT, self.t_u32, &[v, 0])
    }

    fn u32c(&mut self, v: u32) -> u32 {
        self.b.const_u32(self.t_u32, v)
    }

    fn u64c(&mut self, v: u64) -> u32 {
        self.b.const_u64(self.t_u64, v)
    }

    fn widen(&mut self, v: u32) -> u32 {
        self.b.op_res(OP_UCONVERT, self.t_u64, &[v])
    }

    fn add64(&mut self, a: u32, b: u32) -> u32 {
        self.b.op_res(OP_IADD, self.t_u64, &[a, b])
    }

    fn offset(&mut self, base: u32, index: u32, scale: u64) -> u32 {
        let w = self.widen(index);
        let s = self.u64c(scale);
        let bytes = self.b.op_res(OP_IMUL, self.t_u64, &[w, s]);
        self.add64(base, bytes)
    }

    fn load32(&mut self, addr: u32) -> u32 {
        let p = self.b.op_res(OP_CONVERT_UTOPTR, self.p_mem_u32, &[addr]);
        self.b
            .op_res(OP_LOAD, self.t_u32, &[p, MEM_ACCESS_ALIGNED, 4])
    }

    fn store32(&mut self, addr: u32, val: u32) {
        let p = self.b.op_res(OP_CONVERT_UTOPTR, self.p_mem_u32, &[addr]);
        self.b.inst(OP_STORE, &[p, val, MEM_ACCESS_ALIGNED, 4]);
    }

    fn atomic_add32(&mut self, addr: u32, delta: u32) -> u32 {
        let p = self.b.op_res(OP_CONVERT_UTOPTR, self.p_mem_u32, &[addr]);
        let scope = self.u32c(SCOPE_DEVICE);
        let sem = self.u32c(SEMANTICS_NONE);
        self.b
            .op_res(OP_ATOMIC_IADD, self.t_u32, &[p, scope, sem, delta])
    }

    fn id(&mut self) -> u32 {
        self.b.id()
    }

    fn label(&mut self, id: u32) {
        self.b.inst(OP_LABEL, &[id]);
    }

    fn branch(&mut self, to: u32) {
        self.b.inst(OP_BRANCH, &[to]);
    }

    fn select_if(&mut self, cond: u32, then_blk: u32, merge_blk: u32) {
        self.b.inst(OP_SELECTION_MERGE, &[merge_blk, 0]);
        self.b
            .inst(OP_BRANCH_CONDITIONAL, &[cond, then_blk, merge_blk]);
    }

    fn op(&mut self, op: u16, ty: u32, operands: &[u32]) -> u32 {
        self.b.op_res(op, ty, operands)
    }
}

/// Header at `src_vb - 0x20`: `[bias.x, bias.y, bias.z, swizzle, scale.x, scale.y, scale.z, _]`.
/// Each vertex is 2 dwords `(w0, w1)` at `src_vb + i * src_stride`:
///   `q0 = w0 >> 8`, `q1 = ((w1 & 0xFFFF) << 8) | (w0 & 0xFF)`, `q2 = w1 >> 16`.
///   `f[k] = float(q[k]) * scale[k] + bias[k]`.
///   swizzle 0: `(f2, f1, f0)`; swizzle 1: `(f1, f2, f0)`; else: `(f0, f1, f2)`.
pub fn decode_quant24_spirv() -> Vec<u32> {
    quant24(false)
}

fn quant24(batched: bool) -> Vec<u32> {
    let fields = [true, true, false, false];
    let mut k = K::new(if batched { &[true] } else { &fields }, 64);
    let body = k.id();
    let done = k.id();
    k.begin();

    let [src_vb, dst_vb, count, stride] = k.decode_args(batched, fields);

    let i = k.invocation();
    let in_range = k.op(OP_ULESS_THAN, k.t_bool, &[i, count]);
    k.select_if(in_range, body, done);
    k.label(body);

    let c32_64 = k.u64c(32);
    let hdr = k.op(OP_ISUB, k.t_u64, &[src_vb, c32_64]);
    let load_f32 = |k: &mut K, base: u32, off: u64| -> u32 {
        let a = if off == 0 {
            base
        } else {
            let d = k.u64c(off);
            k.add64(base, d)
        };
        let bits = k.load32(a);
        k.op(OP_BITCAST, k.t_f32, &[bits])
    };
    let b0 = load_f32(&mut k, hdr, 0);
    let b1 = load_f32(&mut k, hdr, 4);
    let b2 = load_f32(&mut k, hdr, 8);
    let c12_64 = k.u64c(12);
    let sw_addr = k.add64(hdr, c12_64);
    let swizzle = k.load32(sw_addr);
    let s0 = load_f32(&mut k, hdr, 16);
    let s1 = load_f32(&mut k, hdr, 20);
    let s2 = load_f32(&mut k, hdr, 24);

    let i64 = k.widen(i);
    let stride64 = k.widen(stride);
    let voff = k.op(OP_IMUL, k.t_u64, &[i64, stride64]);
    let vaddr = k.add64(src_vb, voff);
    let w0 = k.load32(vaddr);
    let c4_64 = k.u64c(4);
    let vaddr4 = k.add64(vaddr, c4_64);
    let w1 = k.load32(vaddr4);

    let c8 = k.u32c(8);
    let c16 = k.u32c(16);
    let m8 = k.u32c(0xFF);
    let m16 = k.u32c(0xFFFF);
    let q0 = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[w0, c8]);
    let w1_lo = k.op(OP_BITWISE_AND, k.t_u32, &[w1, m16]);
    let w1_sh = k.op(OP_SHIFT_LEFT_LOGICAL, k.t_u32, &[w1_lo, c8]);
    let w0_lo = k.op(OP_BITWISE_AND, k.t_u32, &[w0, m8]);
    let q1 = k.op(OP_BITWISE_OR, k.t_u32, &[w1_sh, w0_lo]);
    let q2 = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[w1, c16]);

    let fq0 = k.op(OP_CONVERT_UTOF, k.t_f32, &[q0]);
    let fq1 = k.op(OP_CONVERT_UTOF, k.t_f32, &[q1]);
    let fq2 = k.op(OP_CONVERT_UTOF, k.t_f32, &[q2]);
    let p0 = k.op(OP_FMUL, k.t_f32, &[fq0, s0]);
    let f0 = k.op(OP_FADD, k.t_f32, &[p0, b0]);
    let p1 = k.op(OP_FMUL, k.t_f32, &[fq1, s1]);
    let f1 = k.op(OP_FADD, k.t_f32, &[p1, b1]);
    let p2 = k.op(OP_FMUL, k.t_f32, &[fq2, s2]);
    let f2 = k.op(OP_FADD, k.t_f32, &[p2, b2]);

    let c0 = k.u32c(0);
    let c1 = k.u32c(1);
    let is_sw0 = k.op(OP_IEQUAL, k.t_bool, &[swizzle, c0]);
    let is_sw1 = k.op(OP_IEQUAL, k.t_bool, &[swizzle, c1]);
    let ox_12 = k.op(OP_SELECT, k.t_f32, &[is_sw1, f1, f0]);
    let ox = k.op(OP_SELECT, k.t_f32, &[is_sw0, f2, ox_12]);
    let oy_12 = k.op(OP_SELECT, k.t_f32, &[is_sw1, f2, f1]);
    let oy = k.op(OP_SELECT, k.t_f32, &[is_sw0, f1, oy_12]);
    let oz_12 = k.op(OP_SELECT, k.t_f32, &[is_sw1, f0, f2]);
    let oz = k.op(OP_SELECT, k.t_f32, &[is_sw0, f0, oz_12]);

    let bx = k.op(OP_BITCAST, k.t_u32, &[ox]);
    let by = k.op(OP_BITCAST, k.t_u32, &[oy]);
    let bz = k.op(OP_BITCAST, k.t_u32, &[oz]);

    let out = k.offset(dst_vb, i, 12);
    k.store32(out, bx);
    let out4 = k.add64(out, c4_64);
    k.store32(out4, by);
    let c8_64 = k.u64c(8);
    let out8 = k.add64(out, c8_64);
    k.store32(out8, bz);

    k.branch(done);
    k.label(done);
    k.end()
}

/// 1 thread per triangle, fixed-stride (`VK_INDEX_TYPE_UINT32`, 12 bytes/tri).
pub fn decode_meshlet_ib_spirv() -> Vec<u32> {
    meshlet_indices(false, false)
}

fn meshlet_indices(short: bool, batched: bool) -> Vec<u32> {
    let fields = [true, true, false, false, false, false];
    let mut k = K::new(if batched { &[true] } else { &fields }, 64);
    let half = short.then(|| {
        k.b.cap(CAP_INT16);
        k.b.cap(CAP_STORAGE_BUFFER_16BIT_ACCESS);
        let ty = k.b.ty_uint(16);
        (ty, k.b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, ty))
    });
    let body = k.id();
    let valid_hdr = k.id();
    let zero_hdr = k.id();
    let valid_mesh = k.id();
    let zero_mesh = k.id();
    let after_mesh = k.id();
    let after_hdr = k.id();
    let done = k.id();
    k.begin();

    let [src_ib, dst_ib, tri_count, vcount, flip_winding, _] = k.decode_args(batched, fields);

    let t = k.invocation();
    let in_range = k.op(OP_ULESS_THAN, k.t_bool, &[t, tri_count]);
    k.select_if(in_range, body, done);
    k.label(body);

    let zero32 = k.u32c(0);
    let c4_64 = k.u64c(4);
    let bytes = if short { 2 } else { 4 };
    let out = k.offset(dst_ib, t, 3 * bytes);
    let second = k.u64c(bytes);
    let third = k.u64c(2 * bytes);
    let indices = [out, k.add64(out, second), k.add64(out, third)];
    let write = |k: &mut K, values: [u32; 3]| {
        for (addr, value) in indices.into_iter().zip(values) {
            if let Some((ty, ptr)) = half {
                let p = k.op(OP_CONVERT_UTOPTR, ptr, &[addr]);
                let v = k.op(OP_UCONVERT, ty, &[value]);
                k.b.inst(OP_STORE, &[p, v, MEM_ACCESS_ALIGNED, 2]);
            } else {
                k.store32(addr, value);
            }
        }
    };

    let align4 = k.u64c(!3u64);
    let ib = k.op(OP_BITWISE_AND, k.t_u64, &[src_ib, align4]);
    let w0 = k.load32(ib);
    let ib4 = k.add64(ib, c4_64);
    let w1 = k.load32(ib4);
    let mesh_mask = k.u32c(0x1_FFFF);
    let num_meshlets = k.op(OP_BITWISE_AND, k.t_u32, &[w0, mesh_mask]);
    let has_meshlets = k.op(OP_INOT_EQUAL, k.t_bool, &[num_meshlets, zero32]);
    let t_valid = k.op(OP_ULESS_THAN, k.t_bool, &[t, w1]);
    let ok_hdr = k.op(OP_LOGICAL_AND, k.t_bool, &[has_meshlets, t_valid]);
    k.b.inst(OP_SELECTION_MERGE, &[after_hdr, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[ok_hdr, valid_hdr, zero_hdr]);

    k.label(valid_hdr);
    let c12_64 = k.u64c(12);
    let nm64 = k.widen(num_meshlets);
    let c16_64 = k.u64c(16);
    let mhdr_bytes = k.op(OP_IMUL, k.t_u64, &[nm64, c16_64]);
    let packed_off = k.add64(c12_64, mhdr_bytes);
    let nt64 = k.widen(w1);
    let packed_bytes = k.op(OP_IMUL, k.t_u64, &[nt64, c4_64]);
    let vi_off = k.add64(packed_off, packed_bytes);
    let packed_base = k.add64(ib, packed_off);
    let packed_addr = k.offset(packed_base, t, 4);
    let packed = k.load32(packed_addr);

    let m7 = k.u32c(0x7F);
    let m11 = k.u32c(0x7FF);
    let s7 = k.u32c(7);
    let s14 = k.u32c(14);
    let s21 = k.u32c(21);
    let i0_loc = k.op(OP_BITWISE_AND, k.t_u32, &[packed, m7]);
    let sh7 = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[packed, s7]);
    let i1_loc = k.op(OP_BITWISE_AND, k.t_u32, &[sh7, m7]);
    let sh14 = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[packed, s14]);
    let i2_loc = k.op(OP_BITWISE_AND, k.t_u32, &[sh14, m7]);
    let sh21 = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[packed, s21]);
    let meshlet_id = k.op(OP_BITWISE_AND, k.t_u32, &[sh21, m11]);

    let ok_mesh = k.op(OP_ULESS_THAN, k.t_bool, &[meshlet_id, num_meshlets]);
    k.b.inst(OP_SELECTION_MERGE, &[after_mesh, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[ok_mesh, valid_mesh, zero_mesh]);

    k.label(valid_mesh);
    let hdr_base = k.add64(ib, c12_64);
    let m_addr = k.offset(hdr_base, meshlet_id, 16);
    let m0 = k.load32(m_addr);
    let m_addr4 = k.add64(m_addr, c4_64);
    let m1 = k.load32(m_addr4);
    let c2 = k.u32c(2);
    let c3 = k.u32c(3);
    let bit16 = k.u32c(0x1_0000);
    let mask16 = k.u32c(0xFFFF);
    let m0_sh = k.op(OP_SHIFT_LEFT_LOGICAL, k.t_u32, &[m0, c2]);
    let m0_hi = k.op(OP_BITWISE_AND, k.t_u32, &[m0_sh, bit16]);
    let m1_lo = k.op(OP_BITWISE_AND, k.t_u32, &[m1, mask16]);
    let base_vi = k.op(OP_BITWISE_OR, k.t_u32, &[m0_hi, m1_lo]);

    let vi_base = k.add64(ib, vi_off);
    let c2_64 = k.u64c(2);
    let load_vi = |k: &mut K, loc: u32| -> u32 {
        let idx = k.op(OP_IADD, k.t_u32, &[base_vi, loc]);
        let byte_addr = k.offset(vi_base, idx, 2);
        if let Some((ty, ptr)) = half {
            let p = k.op(OP_CONVERT_UTOPTR, ptr, &[byte_addr]);
            let value = k.op(OP_LOAD, ty, &[p, MEM_ACCESS_ALIGNED, 2]);
            return k.op(OP_UCONVERT, k.t_u32, &[value]);
        }
        let aligned = k.op(OP_BITWISE_AND, k.t_u64, &[byte_addr, align4]);
        let word = k.load32(aligned);
        let rem64 = k.op(OP_BITWISE_AND, k.t_u64, &[byte_addr, c2_64]);
        let rem32 = k.op(OP_UCONVERT, k.t_u32, &[rem64]);
        let sh = k.op(OP_SHIFT_LEFT_LOGICAL, k.t_u32, &[rem32, c3]);
        let shifted = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[word, sh]);
        k.op(OP_BITWISE_AND, k.t_u32, &[shifted, mask16])
    };
    let v0_raw = load_vi(&mut k, i0_loc);
    let v1 = load_vi(&mut k, i1_loc);
    let v2_raw = load_vi(&mut k, i2_loc);
    let flip = k.op(OP_INOT_EQUAL, k.t_bool, &[flip_winding, zero32]);
    let v0 = k.op(OP_SELECT, k.t_u32, &[flip, v2_raw, v0_raw]);
    let v2 = k.op(OP_SELECT, k.t_u32, &[flip, v0_raw, v2_raw]);

    let ok0 = k.op(OP_ULESS_THAN, k.t_bool, &[v0, vcount]);
    let ok1 = k.op(OP_ULESS_THAN, k.t_bool, &[v1, vcount]);
    let ok2 = k.op(OP_ULESS_THAN, k.t_bool, &[v2, vcount]);
    let ok01 = k.op(OP_LOGICAL_AND, k.t_bool, &[ok0, ok1]);
    let ok_all = k.op(OP_LOGICAL_AND, k.t_bool, &[ok01, ok2]);
    let o0 = k.op(OP_SELECT, k.t_u32, &[ok_all, v0, zero32]);
    let o1 = k.op(OP_SELECT, k.t_u32, &[ok_all, v1, zero32]);
    let o2 = k.op(OP_SELECT, k.t_u32, &[ok_all, v2, zero32]);
    write(&mut k, [o0, o1, o2]);
    k.branch(after_mesh);

    k.label(zero_mesh);
    write(&mut k, [zero32; 3]);
    k.branch(after_mesh);

    k.label(after_mesh);
    k.branch(after_hdr);

    k.label(zero_hdr);
    write(&mut k, [zero32; 3]);
    k.branch(after_hdr);

    k.label(after_hdr);
    k.branch(done);
    k.label(done);
    k.end()
}

/// GPU TLAS instance pass: rewrites invalid transforms to inactive, resolves BLAS VAs through the hash table, optionally counts `REMAP_STAT_*`.
pub fn remap_instances_spirv() -> Vec<u32> {
    remap_instances(true)
}

fn remap_instances(count_resolved: bool) -> Vec<u32> {
    let mut k = K::new(&[true, true, true, true, false, false, false, false], 64);
    let body = k.id();
    let on_bad_xfm = k.id();
    let on_bad_xfm_stat = k.id();
    let after_bad_xfm_stat = k.id();
    let on_valid_xfm = k.id();
    let do_probe = k.id();
    let loop_hdr = k.id();
    let loop_chk = k.id();
    let loop_step = k.id();
    let loop_cmp = k.id();
    let loop_hit = k.id();
    let loop_cont = k.id();
    let loop_exit = k.id();
    let after_probe = k.id();
    let on_found = k.id();
    let on_found_stat = k.id();
    let on_left_named = k.id();
    let after_left_named = k.id();
    let after_found_stat = k.id();
    let on_not_found = k.id();
    let on_passthrough = k.id();
    let on_pt_stat = k.id();
    let after_pt_stat = k.id();
    let on_miss = k.id();
    let on_miss_stat = k.id();
    let after_miss_stat = k.id();
    let on_missing = k.id();
    let on_first_missing = k.id();
    let after_first_missing = k.id();
    let after_missing = k.id();
    let after_not_found = k.id();
    let after_store = k.id();
    let after_xfm = k.id();
    let done = k.id();
    k.begin();

    let p_fn_u32 = k.p_fn_u32;
    let step_var = k.op(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION]);
    let found_var = k.op(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION]);
    let h_lo_var = k.op(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION]);
    let h_hi_var = k.op(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION]);

    let src_va = k.arg(0);
    let dst_va = k.arg(1);
    let table_va = k.arg(2);
    let stats_va = k.arg(3);
    let num_instances = k.arg(4);
    let table_mask = k.arg(5);
    let passthrough_unmapped = k.arg(6);

    let idx = k.invocation();
    let in_range = k.op(OP_ULESS_THAN, k.t_bool, &[idx, num_instances]);
    k.select_if(in_range, body, done);
    k.label(body);

    let zero32 = k.u32c(0);
    let one32 = k.u32c(1);
    let f_one_bits = k.u32c(0x3F80_0000);
    let exp_mask = k.u32c(0x7F80_0000);
    let abs_mask = k.u32c(0x7FFF_FFFF);
    let zero64 = k.u64c(0);
    let c4_64 = k.u64c(4);
    let c8_64 = k.u64c(8);

    let src = k.offset(src_va, idx, 64);
    let dst = k.offset(dst_va, idx, 64);

    let mut xfm_w = [0u32; 12];
    let mut all_finite = 0u32;
    for (w_idx, slot) in xfm_w.iter_mut().enumerate() {
        let off = k.u64c((w_idx as u64) * 4);
        let s = k.add64(src, off);
        let v = k.load32(s);
        *slot = v;
        let exp = k.op(OP_BITWISE_AND, k.t_u32, &[v, exp_mask]);
        let fin = k.op(OP_INOT_EQUAL, k.t_bool, &[exp, exp_mask]);
        all_finite = if w_idx == 0 {
            fin
        } else {
            k.op(OP_LOGICAL_AND, k.t_bool, &[all_finite, fin])
        };
    }

    let m00 = k.op(OP_BITCAST, k.t_f32, &[xfm_w[0]]);
    let m01 = k.op(OP_BITCAST, k.t_f32, &[xfm_w[1]]);
    let m02 = k.op(OP_BITCAST, k.t_f32, &[xfm_w[2]]);
    let m10 = k.op(OP_BITCAST, k.t_f32, &[xfm_w[4]]);
    let m11 = k.op(OP_BITCAST, k.t_f32, &[xfm_w[5]]);
    let m12 = k.op(OP_BITCAST, k.t_f32, &[xfm_w[6]]);
    let m20 = k.op(OP_BITCAST, k.t_f32, &[xfm_w[8]]);
    let m21 = k.op(OP_BITCAST, k.t_f32, &[xfm_w[9]]);
    let m22 = k.op(OP_BITCAST, k.t_f32, &[xfm_w[10]]);

    let p0a = k.op(OP_FMUL, k.t_f32, &[m11, m22]);
    let p0b = k.op(OP_FMUL, k.t_f32, &[m12, m21]);
    let c0 = k.op(OP_FSUB, k.t_f32, &[p0a, p0b]);

    let p1a = k.op(OP_FMUL, k.t_f32, &[m10, m22]);
    let p1b = k.op(OP_FMUL, k.t_f32, &[m12, m20]);
    let c1 = k.op(OP_FSUB, k.t_f32, &[p1a, p1b]);

    let p2a = k.op(OP_FMUL, k.t_f32, &[m10, m21]);
    let p2b = k.op(OP_FMUL, k.t_f32, &[m11, m20]);
    let c2 = k.op(OP_FSUB, k.t_f32, &[p2a, p2b]);

    let t0 = k.op(OP_FMUL, k.t_f32, &[m00, c0]);
    let t1 = k.op(OP_FMUL, k.t_f32, &[m01, c1]);
    let t2 = k.op(OP_FMUL, k.t_f32, &[m02, c2]);
    let t01 = k.op(OP_FSUB, k.t_f32, &[t0, t1]);
    let det = k.op(OP_FADD, k.t_f32, &[t01, t2]);

    let det_bits = k.op(OP_BITCAST, k.t_u32, &[det]);
    let det_exp = k.op(OP_BITWISE_AND, k.t_u32, &[det_bits, exp_mask]);
    let det_fin = k.op(OP_INOT_EQUAL, k.t_bool, &[det_exp, exp_mask]);
    let det_abs = k.op(OP_BITWISE_AND, k.t_u32, &[det_bits, abs_mask]);
    let det_nz = k.op(OP_INOT_EQUAL, k.t_bool, &[det_abs, zero32]);
    let det_ok = k.op(OP_LOGICAL_AND, k.t_bool, &[det_fin, det_nz]);
    let xfm_valid = k.op(OP_LOGICAL_AND, k.t_bool, &[all_finite, det_ok]);

    let c48_64 = k.u64c(48);
    let c52_64 = k.u64c(52);
    let c56_64 = k.u64c(56);
    let c60_64 = k.u64c(60);
    let s48 = k.add64(src, c48_64);
    let s52 = k.add64(src, c52_64);
    let s56 = k.add64(src, c56_64);
    let s60 = k.add64(src, c60_64);
    let d12 = k.load32(s48);
    let d13 = k.load32(s52);
    let c_lo = k.load32(s56);
    let c_hi = k.load32(s60);

    let d48 = k.add64(dst, c48_64);
    let d52 = k.add64(dst, c52_64);
    let d56 = k.add64(dst, c56_64);
    let d60 = k.add64(dst, c60_64);
    let mask_zero = k.u32c(0x00FF_FFFF);
    let has_stats = k.op(OP_INOT_EQUAL, k.t_bool, &[stats_va, zero64]);

    k.b.inst(OP_SELECTION_MERGE, &[after_xfm, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[xfm_valid, on_valid_xfm, on_bad_xfm]);

    k.label(on_bad_xfm);
    for w_idx in 0..12u64 {
        let off = k.u64c(w_idx * 4);
        let d = k.add64(dst, off);
        let val = if w_idx == 0 || w_idx == 5 || w_idx == 10 {
            f_one_bits
        } else {
            zero32
        };
        k.store32(d, val);
    }
    let d12_bad = k.op(OP_BITWISE_AND, k.t_u32, &[d12, mask_zero]);
    k.store32(d48, d12_bad);
    k.store32(d52, d13);
    k.store32(d56, zero32);
    k.store32(d60, zero32);
    k.select_if(has_stats, on_bad_xfm_stat, after_bad_xfm_stat);
    k.label(on_bad_xfm_stat);
    let san_addr = k.add64(stats_va, c8_64);
    let _ = k.atomic_add32(san_addr, one32);
    k.branch(after_bad_xfm_stat);
    k.label(after_bad_xfm_stat);
    k.branch(after_xfm);

    k.label(on_valid_xfm);
    for (w_idx, &v) in xfm_w.iter().enumerate() {
        let off = k.u64c((w_idx as u64) * 4);
        let d = k.add64(dst, off);
        k.store32(d, v);
    }

    k.b.inst(OP_STORE, &[found_var, zero32]);
    k.b.inst(OP_STORE, &[h_lo_var, zero32]);
    k.b.inst(OP_STORE, &[h_hi_var, zero32]);

    let c_nz = k.op(OP_BITWISE_OR, k.t_u32, &[c_lo, c_hi]);
    let has_va = k.op(OP_INOT_EQUAL, k.t_bool, &[c_nz, zero32]);
    let has_tbl = k.op(OP_INOT_EQUAL, k.t_bool, &[table_va, zero64]);
    let should_probe = k.op(OP_LOGICAL_AND, k.t_bool, &[has_va, has_tbl]);
    k.select_if(should_probe, do_probe, after_probe);

    k.label(do_probe);
    // Exact Murmur-style hash matching `types::hash_u64`.
    let k1 = k.u32c(0x9e37_79b9);
    let k2 = k.u32c(0x85eb_ca6b);
    let k3 = k.u32c(0xc2b2_ae35);
    let s16 = k.u32c(16);
    let s13 = k.u32c(13);
    let hm = k.op(OP_IMUL, k.t_u32, &[c_hi, k1]);
    let h0 = k.op(OP_BITWISE_XOR, k.t_u32, &[c_lo, hm]);
    let h0_s = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[h0, s16]);
    let h1 = k.op(OP_BITWISE_XOR, k.t_u32, &[h0, h0_s]);
    let h2 = k.op(OP_IMUL, k.t_u32, &[h1, k2]);
    let h2_s = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[h2, s13]);
    let h3 = k.op(OP_BITWISE_XOR, k.t_u32, &[h2, h2_s]);
    let h4 = k.op(OP_IMUL, k.t_u32, &[h3, k3]);
    let h4_s = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[h4, s16]);
    let hash = k.op(OP_BITWISE_XOR, k.t_u32, &[h4, h4_s]);

    let max_probes = k.u32c(128);
    k.b.inst(OP_STORE, &[step_var, zero32]);
    k.branch(loop_hdr);

    k.label(loop_hdr);
    k.b.inst(OP_LOOP_MERGE, &[loop_exit, loop_cont, 0]);
    k.branch(loop_chk);

    k.label(loop_chk);
    let step = k.op(OP_LOAD, k.t_u32, &[step_var]);
    let cont_ok = k.op(OP_ULESS_THAN, k.t_bool, &[step, max_probes]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[cont_ok, loop_step, loop_exit]);

    k.label(loop_step);
    let h_plus = k.op(OP_IADD, k.t_u32, &[hash, step]);
    let slot = k.op(OP_BITWISE_AND, k.t_u32, &[h_plus, table_mask]);
    let entry_addr = k.offset(table_va, slot, 16);
    let row_ty = k.b.ty_vec(k.t_u32, 4);
    let row_ptr = k.b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, row_ty);
    let entry = k.op(OP_CONVERT_UTOPTR, row_ptr, &[entry_addr]);
    let row = k.op(OP_LOAD, row_ty, &[entry, MEM_ACCESS_ALIGNED, 4]);
    let e_lo = k.op(OP_COMPOSITE_EXTRACT, k.t_u32, &[row, 0]);
    let e_hi = k.op(OP_COMPOSITE_EXTRACT, k.t_u32, &[row, 1]);
    let e_nz = k.op(OP_BITWISE_OR, k.t_u32, &[e_lo, e_hi]);
    let is_empty = k.op(OP_IEQUAL, k.t_bool, &[e_nz, zero32]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[is_empty, loop_exit, loop_cmp]);

    k.label(loop_cmp);
    let eq_lo = k.op(OP_IEQUAL, k.t_bool, &[e_lo, c_lo]);
    let eq_hi = k.op(OP_IEQUAL, k.t_bool, &[e_hi, c_hi]);
    let matched = k.op(OP_LOGICAL_AND, k.t_bool, &[eq_lo, eq_hi]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[matched, loop_hit, loop_cont]);

    k.label(loop_hit);
    let v_lo = k.op(OP_COMPOSITE_EXTRACT, k.t_u32, &[row, 2]);
    let v_hi = k.op(OP_COMPOSITE_EXTRACT, k.t_u32, &[row, 3]);
    k.b.inst(OP_STORE, &[h_lo_var, v_lo]);
    k.b.inst(OP_STORE, &[h_hi_var, v_hi]);
    k.b.inst(OP_STORE, &[found_var, one32]);
    k.branch(loop_exit);

    k.label(loop_cont);
    let next_step = k.op(OP_IADD, k.t_u32, &[step, one32]);
    k.b.inst(OP_STORE, &[step_var, next_step]);
    k.branch(loop_hdr);

    k.label(loop_exit);
    k.branch(after_probe);

    k.label(after_probe);
    let found = k.op(OP_LOAD, k.t_u32, &[found_var]);
    let is_found = k.op(OP_INOT_EQUAL, k.t_bool, &[found, zero32]);
    k.b.inst(OP_SELECTION_MERGE, &[after_store, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[is_found, on_found, on_not_found]);

    k.label(on_found);
    let row_lo = k.op(OP_LOAD, k.t_u32, &[h_lo_var]);
    let out_hi = k.op(OP_LOAD, k.t_u32, &[h_hi_var]);
    let row_left = k.u32c(REMAP_ROW_LEFT as u32);
    let not_left = k.u32c(!(REMAP_ROW_LEFT as u32));
    let out_lo = k.op(OP_BITWISE_AND, k.t_u32, &[row_lo, not_left]);
    k.store32(d48, d12);
    k.store32(d52, d13);
    k.store32(d56, out_lo);
    k.store32(d60, out_hi);
    k.select_if(has_stats, on_found_stat, after_found_stat);
    k.label(on_found_stat);
    if count_resolved {
        k.atomic_add32(stats_va, one32);
    }
    let left_bit = k.op(OP_BITWISE_AND, k.t_u32, &[row_lo, row_left]);
    let is_left = k.op(OP_INOT_EQUAL, k.t_bool, &[left_bit, zero32]);
    let found_mask_bits = k.u32c(0xFF00_0000);
    let found_mask = k.op(OP_BITWISE_AND, k.t_u32, &[d12, found_mask_bits]);
    let found_named = k.op(OP_INOT_EQUAL, k.t_bool, &[found_mask, zero32]);
    let left_named = k.op(OP_LOGICAL_AND, k.t_bool, &[is_left, found_named]);
    k.select_if(left_named, on_left_named, after_left_named);
    k.label(on_left_named);
    let left_named_off = k.u64c((REMAP_STAT_LEFT_NAMED * 4) as u64);
    let left_named_addr = k.add64(stats_va, left_named_off);
    let _ = k.atomic_add32(left_named_addr, one32);
    k.branch(after_left_named);
    k.label(after_left_named);
    k.branch(after_found_stat);
    k.label(after_found_stat);
    k.branch(after_store);

    k.label(on_not_found);
    let allow_pt = k.op(OP_INOT_EQUAL, k.t_bool, &[passthrough_unmapped, zero32]);
    let do_pt = k.op(OP_LOGICAL_AND, k.t_bool, &[has_va, allow_pt]);
    k.b.inst(OP_SELECTION_MERGE, &[after_not_found, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[do_pt, on_passthrough, on_miss]);

    // In-place structure memory: title VA is already the host AS device address.
    k.label(on_passthrough);
    k.store32(d48, d12);
    k.store32(d52, d13);
    k.store32(d56, c_lo);
    k.store32(d60, c_hi);
    if count_resolved {
        k.select_if(has_stats, on_pt_stat, after_pt_stat);
        k.label(on_pt_stat);
        k.atomic_add32(stats_va, one32);
        k.branch(after_pt_stat);
        k.label(after_pt_stat);
    }
    k.branch(after_not_found);

    k.label(on_miss);
    let d12_masked = k.op(OP_BITWISE_AND, k.t_u32, &[d12, mask_zero]);
    k.store32(d48, d12_masked);
    k.store32(d52, d13);
    k.store32(d56, zero32);
    k.store32(d60, zero32);
    let want_miss_stat = k.op(OP_LOGICAL_AND, k.t_bool, &[has_va, has_stats]);
    k.select_if(want_miss_stat, on_miss_stat, after_miss_stat);
    k.label(on_miss_stat);
    let miss_addr = k.add64(stats_va, c4_64);
    let _ = k.atomic_add32(miss_addr, one32);
    // A miss the title can reach (mask != 0) is a missing structure; the first one counted
    // leaves its index and address. What the instance becomes is decided above, not here.
    let mask_bits = k.u32c(0xFF00_0000);
    let inst_mask = k.op(OP_BITWISE_AND, k.t_u32, &[d12, mask_bits]);
    let masked_in = k.op(OP_INOT_EQUAL, k.t_bool, &[inst_mask, zero32]);
    k.select_if(masked_in, on_missing, after_missing);
    k.label(on_missing);
    let missing_off = k.u64c((REMAP_STAT_MISSING * 4) as u64);
    let missing_addr = k.add64(stats_va, missing_off);
    let before = k.atomic_add32(missing_addr, one32);
    let is_first = k.op(OP_IEQUAL, k.t_bool, &[before, zero32]);
    k.select_if(is_first, on_first_missing, after_first_missing);
    k.label(on_first_missing);
    for (word, value) in [
        (REMAP_STAT_FIRST_INDEX, idx),
        (REMAP_STAT_FIRST_BLAS_LO, c_lo),
        (REMAP_STAT_FIRST_BLAS_HI, c_hi),
    ] {
        let off = k.u64c((word * 4) as u64);
        let at = k.add64(stats_va, off);
        k.store32(at, value);
    }
    k.branch(after_first_missing);
    k.label(after_first_missing);
    k.branch(after_missing);
    k.label(after_missing);
    k.branch(after_miss_stat);
    k.label(after_miss_stat);
    k.branch(after_not_found);

    k.label(after_not_found);
    k.branch(after_store);

    k.label(after_store);
    k.branch(after_xfm);

    k.label(after_xfm);
    k.branch(done);
    k.label(done);
    k.end()
}

pub fn copy_dwords_spirv() -> Vec<u32> {
    let mut k = K::new(&[true, true, false, false], 64);
    let body = k.id();
    let done = k.id();
    k.begin();

    let src_va = k.arg(0);
    let dst_va = k.arg(1);
    let count = k.arg(2);
    let i = k.invocation();
    let in_range = k.op(OP_ULESS_THAN, k.t_bool, &[i, count]);
    k.select_if(in_range, body, done);
    k.label(body);

    let s = k.offset(src_va, i, 4);
    let d = k.offset(dst_va, i, 4);
    let v = k.load32(s);
    k.store32(d, v);

    k.branch(done);
    k.label(done);
    k.end()
}

pub fn cpu_decode_quant24(
    header_bytes: &[u8; 32],
    vertex_bytes: &[u8],
    vertex_count: usize,
    stride: usize,
) -> Vec<[f32; 3]> {
    let f32_at = |b: &[u8], off: usize| f32::from_le_bytes(b[off..off + 4].try_into().unwrap());
    let u32_at = |b: &[u8], off: usize| u32::from_le_bytes(b[off..off + 4].try_into().unwrap());
    let bias = [
        f32_at(header_bytes, 0),
        f32_at(header_bytes, 4),
        f32_at(header_bytes, 8),
    ];
    let swizzle = u32_at(header_bytes, 12);
    let scale = [
        f32_at(header_bytes, 16),
        f32_at(header_bytes, 20),
        f32_at(header_bytes, 24),
    ];
    let mut out = Vec::with_capacity(vertex_count);
    for i in 0..vertex_count {
        let off = i * stride;
        let w0 = u32_at(vertex_bytes, off);
        let w1 = u32_at(vertex_bytes, off + 4);
        let q0 = w0 >> 8;
        let q1 = ((w1 & 0xFFFF) << 8) | (w0 & 0xFF);
        let q2 = w1 >> 16;
        let f0 = (q0 as f32) * scale[0] + bias[0];
        let f1 = (q1 as f32) * scale[1] + bias[1];
        let f2 = (q2 as f32) * scale[2] + bias[2];
        let v = match swizzle {
            0 => [f2, f1, f0],
            1 => [f1, f2, f0],
            _ => [f0, f1, f2],
        };
        out.push(v);
    }
    out
}

pub fn cpu_decode_meshlet_ib(
    ib_bytes: &[u8],
    tri_count: usize,
    vcount: u32,
    flip_winding: bool,
) -> Vec<[u32; 3]> {
    let u32_at = |off: usize| u32::from_le_bytes(ib_bytes[off..off + 4].try_into().unwrap());
    let u16_at = |off: usize| u16::from_le_bytes(ib_bytes[off..off + 2].try_into().unwrap());
    let w0 = u32_at(0);
    let w1 = u32_at(4);
    let num_meshlets = w0 & 0x1_FFFF;
    let packed_off = 12 + (num_meshlets as usize) * 16;
    let vi_off = packed_off + (w1 as usize) * 4;
    let mut out = Vec::with_capacity(tri_count);
    for t in 0..tri_count {
        if num_meshlets == 0 || (t as u32) >= w1 {
            out.push([0, 0, 0]);
            continue;
        }
        let packed = u32_at(packed_off + t * 4);
        let i0_loc = packed & 0x7F;
        let i1_loc = (packed >> 7) & 0x7F;
        let i2_loc = (packed >> 14) & 0x7F;
        let meshlet_id = (packed >> 21) & 0x7FF;
        if meshlet_id >= num_meshlets {
            out.push([0, 0, 0]);
            continue;
        }
        let m_off = 12 + (meshlet_id as usize) * 16;
        let m0 = u32_at(m_off);
        let m1 = u32_at(m_off + 4);
        let base_vi = ((m0 << 2) & 0x1_0000) | (m1 & 0xFFFF);
        let load_vi = |loc: u32| u32::from(u16_at(vi_off + ((base_vi + loc) as usize) * 2));
        let v0_raw = load_vi(i0_loc);
        let v1 = load_vi(i1_loc);
        let v2_raw = load_vi(i2_loc);
        let (v0, v2) = if flip_winding {
            (v2_raw, v0_raw)
        } else {
            (v0_raw, v2_raw)
        };
        if v0 < vcount && v1 < vcount && v2 < vcount {
            out.push([v0, v1, v2]);
        } else {
            out.push([0, 0, 0]);
        }
    }
    out
}

#[derive(Clone, Copy)]
pub enum PrepKernel {
    DecodeQuant24 = 0,
    DecodeMeshletIb = 1,
    RemapInstances = 2,
    CopyDwords = 3,
    DecodeMeshletIb16 = 4,
    RemapForTlas = 5,
    Quant24Batch = 6,
    MeshletBatch = 7,
    MeshletBatch16 = 8,
}

const KERNEL_COUNT: usize = PrepKernel::MeshletBatch16 as usize + 1;

pub struct HostRtPipelines {
    ctx: &'static VkContext,
    layout: VkPipelineLayout,
    pipes: Mutex<[VkPipeline; KERNEL_COUNT]>,
}

impl HostRtPipelines {
    pub fn new(ctx: &'static VkContext) -> Result<Self, String> {
        let pc_range = VkPushConstantRange {
            stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
            offset: 0,
            size: 64,
        };
        let info = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            setLayoutCount: 0,
            pSetLayouts: std::ptr::null(),
            pushConstantRangeCount: 1,
            pPushConstantRanges: &pc_range,
        };
        let mut layout = VK_NULL_HANDLE;
        let res = unsafe {
            (ctx.dev.create_pipeline_layout)(ctx.device, &info, std::ptr::null(), &mut layout)
        };
        if res != VK_SUCCESS {
            return Err(format!("vkCreatePipelineLayout(host_rt) failed ({res})"));
        }
        Ok(Self {
            ctx,
            layout,
            pipes: Mutex::new([VK_NULL_HANDLE; KERNEL_COUNT]),
        })
    }

    fn get_or_create(&self, kernel: PrepKernel) -> Result<VkPipeline, String> {
        let idx = kernel as usize;
        let mut pipes = self.pipes.lock().unwrap_or_else(|e| e.into_inner());
        if pipes[idx] != VK_NULL_HANDLE {
            return Ok(pipes[idx]);
        }
        let (spirv, what) = match kernel {
            PrepKernel::DecodeQuant24 => (decode_quant24_spirv(), "ray tracing: 24-bit positions decoded"),
            PrepKernel::DecodeMeshletIb => (decode_meshlet_ib_spirv(), "ray tracing: meshlet indices decoded"),
            PrepKernel::DecodeMeshletIb16 => (meshlet_indices(true, false), "ray tracing: 16-bit meshlet indices decoded"),
            PrepKernel::Quant24Batch => (quant24(true), "ray tracing: 24-bit positions decoded in batches"),
            PrepKernel::MeshletBatch => (meshlet_indices(false, true), "ray tracing: meshlet indices decoded in batches"),
            PrepKernel::MeshletBatch16 => (meshlet_indices(true, true), "ray tracing: 16-bit meshlet indices decoded in batches"),
            PrepKernel::RemapInstances => (remap_instances_spirv(), "ray tracing: instances remapped"),
            PrepKernel::RemapForTlas => (remap_instances(false), "ray tracing: instances remapped"),
            PrepKernel::CopyDwords => (copy_dwords_spirv(), "ray tracing: words copied"),
        };
        let sm_info = VkShaderModuleCreateInfo {
            sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            codeSize: spirv.len() * 4,
            pCode: spirv.as_ptr(),
        };
        let mut module = VK_NULL_HANDLE;
        let res = unsafe {
            (self.ctx.dev.create_shader_module)(
                self.ctx.device,
                &sm_info,
                std::ptr::null(),
                &mut module,
            )
        };
        if res != VK_SUCCESS {
            return Err(format!("vkCreateShaderModule(host_rt) failed ({res})"));
        }
        let cp_info = VkComputePipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            stage: VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: std::ptr::null(),
                flags: 0,
                stage: VK_SHADER_STAGE_COMPUTE_BIT,
                module,
                pName: c"main".as_ptr(),
                pSpecializationInfo: std::ptr::null(),
            },
            layout: self.layout,
            basePipelineHandle: VK_NULL_HANDLE,
            basePipelineIndex: -1,
        };
        let mut pipe = VK_NULL_HANDLE;
        let res = unsafe {
            (self.ctx.dev.create_compute_pipelines)(
                self.ctx.device,
                self.ctx.pipeline_cache(),
                1,
                &cp_info,
                std::ptr::null(),
                &mut pipe,
            )
        };
        unsafe { (self.ctx.dev.destroy_shader_module)(self.ctx.device, module, std::ptr::null()) };
        if res != VK_SUCCESS || pipe == VK_NULL_HANDLE {
            return Err(format!("vkCreateComputePipelines(host_rt) failed ({res})"));
        }
        crate::vk::probe::ours(what, false, pipe, true);
        pipes[idx] = pipe;
        Ok(pipe)
    }

    pub fn dispatch<T>(
        &self,
        cmd: VkCommandBuffer,
        kernel: PrepKernel,
        args: &T,
        groups: u32,
    ) -> Result<(), String> {
        if groups == 0 {
            return Ok(());
        }
        let pipe = self.get_or_create(kernel)?;
        self.dispatch_pipeline(cmd, pipe, args, groups);
        Ok(())
    }

    pub fn pipeline(&self, kernel: PrepKernel) -> Result<VkPipeline, String> {
        self.get_or_create(kernel)
    }

    pub fn dispatch_pipeline<T>(&self, cmd: VkCommandBuffer, pipe: VkPipeline, args: &T, groups: u32) {
        if groups == 0 {
            return;
        }
        self.dispatch_grid(cmd, pipe, args, groups, 1);
    }

    pub(super) fn dispatch_grid<T>(
        &self,
        cmd: VkCommandBuffer,
        pipe: VkPipeline,
        args: &T,
        groups: u32,
        rows: u32,
    ) {
        unsafe {
            (self.ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
            (self.ctx.dev.cmd_push_constants)(
                cmd,
                self.layout,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                size_of::<T>() as u32,
                (args as *const T).cast(),
            );
            (self.ctx.dev.cmd_dispatch)(cmd, groups, rows, 1);
        }
    }
}

impl Drop for HostRtPipelines {
    fn drop(&mut self) {
        let pipes = self.pipes.get_mut().unwrap_or_else(|e| e.into_inner());
        for p in pipes.iter_mut() {
            if *p != VK_NULL_HANDLE {
                unsafe { (self.ctx.dev.destroy_pipeline)(self.ctx.device, *p, std::ptr::null()) };
                *p = VK_NULL_HANDLE;
            }
        }
        if self.layout != VK_NULL_HANDLE {
            unsafe {
                (self.ctx.dev.destroy_pipeline_layout)(
                    self.ctx.device,
                    self.layout,
                    std::ptr::null(),
                );
            }
            self.layout = VK_NULL_HANDLE;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate_spirv(label: &str, words: &[u32]) {
        assert_eq!(words[0], MAGIC, "{label}: bad SPIR-V magic");
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut child = std::process::Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn spirv-val");
        {
            use std::io::Write as _;
            child.stdin.as_mut().unwrap().write_all(&bytes).unwrap();
        }
        let out = child.wait_with_output().expect("wait spirv-val");
        assert!(
            out.status.success(),
            "{label} failed spirv-val:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn all_host_rt_prep_kernels_pass_spirv_val() {
        validate_spirv("decode_quant24", &decode_quant24_spirv());
        validate_spirv("decode_meshlet_ib", &decode_meshlet_ib_spirv());
        validate_spirv("meshlet_indices_16", &meshlet_indices(true, false));
        validate_spirv("remap_instances", &remap_instances_spirv());
        validate_spirv("remap_for_tlas", &remap_instances(false));
        validate_spirv("copy_dwords", &copy_dwords_spirv());
    }

    #[test]
    fn cpu_quant24_and_meshlet_reference_decoders_match_spec() {
        let q0 = 100u32;
        let q1 = 200u32;
        let q2 = 300u32;
        let w0 = (q0 << 8) | (q1 & 0xFF);
        let w1 = (q2 << 16) | ((q1 >> 8) & 0xFFFF);
        let mut vb = Vec::new();
        vb.extend_from_slice(&w0.to_le_bytes());
        vb.extend_from_slice(&w1.to_le_bytes());
        let make_hdr = |swizzle: u32| -> [u8; 32] {
            let mut h = [0u8; 32];
            h[0..4].copy_from_slice(&1.0f32.to_le_bytes());
            h[4..8].copy_from_slice(&2.0f32.to_le_bytes());
            h[8..12].copy_from_slice(&3.0f32.to_le_bytes());
            h[12..16].copy_from_slice(&swizzle.to_le_bytes());
            h[16..20].copy_from_slice(&0.5f32.to_le_bytes());
            h[20..24].copy_from_slice(&0.25f32.to_le_bytes());
            h[24..28].copy_from_slice(&0.125f32.to_le_bytes());
            h
        };
        assert_eq!(
            cpu_decode_quant24(&make_hdr(2), &vb, 1, 8),
            vec![[51.0, 52.0, 40.5]]
        );
        assert_eq!(
            cpu_decode_quant24(&make_hdr(0), &vb, 1, 8),
            vec![[40.5, 52.0, 51.0]]
        );
        assert_eq!(
            cpu_decode_quant24(&make_hdr(1), &vb, 1, 8),
            vec![[52.0, 40.5, 51.0]]
        );

        let mut ib = Vec::new();
        ib.extend_from_slice(&1u32.to_le_bytes());
        ib.extend_from_slice(&1u32.to_le_bytes());
        ib.extend_from_slice(&0u32.to_le_bytes());
        ib.extend_from_slice(&[0u8; 16]);
        let packed = (1u32 << 7) | (2u32 << 14);
        ib.extend_from_slice(&packed.to_le_bytes());
        for v in [4u16, 5, 6] {
            ib.extend_from_slice(&v.to_le_bytes());
        }
        assert_eq!(cpu_decode_meshlet_ib(&ib, 1, 16, false), vec![[4, 5, 6]]);
        assert_eq!(cpu_decode_meshlet_ib(&ib, 1, 16, true), vec![[6, 5, 4]]);
    }
}
