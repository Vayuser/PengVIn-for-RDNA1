//! The passes' SPIR-V, over the builder of `vk::retile`: a compute entry that takes [`Args`] as push
//! constants and reaches its image through the title's own texture record (a T#), handed to the card
//! in the instruction as the translator hands it on a host of raw descriptors (`image.rs`).

use super::Args;
use crate::vk::retile::spv::*;

const OP_EXT_INST: u16 = 12;
const OP_STORE: u16 = 62;
const OP_ANY: u16 = 154;
pub(super) const OP_BITWISE_OR: u16 = 197;
pub(super) const OP_CONVERT_F_TO_U: u16 = 109;
pub(super) const OP_CONVERT_F_TO_S: u16 = 110;
pub(super) const OP_CONVERT_U_TO_F: u16 = 112;
pub(super) const OP_BITCAST: u16 = 124;
pub(super) const OP_F_ADD: u16 = 129;
pub(super) const OP_F_SUB: u16 = 131;
pub(super) const OP_F_MUL: u16 = 133;
pub(super) const OP_F_DIV: u16 = 136;
pub(super) const OP_I_EQUAL: u16 = 170;
pub(super) const OP_S_GREATER_THAN: u16 = 173;
pub(super) const OP_S_LESS_THAN: u16 = 177;
pub(super) const OP_F_ORD_GREATER_THAN: u16 = 186;
pub(super) const OP_F_ORD_GREATER_THAN_EQUAL: u16 = 190;
pub(super) const OP_F_ORD_LESS_THAN: u16 = 184;
pub(super) const OP_F_NEGATE: u16 = 127;

// Instructions of `GLSL.std.450`.
pub(super) const GLSL_FLOOR: u32 = 8;
pub(super) const GLSL_FRAC: u32 = 10;
pub(super) const GLSL_EXP2: u32 = 29;
pub(super) const GLSL_LOG2: u32 = 30;
pub(super) const GLSL_INVERSE_SQRT: u32 = 32;
pub(super) const GLSL_FMIN: u32 = 37;
pub(super) const GLSL_UMIN: u32 = 38;
pub(super) const GLSL_FMAX: u32 = 40;
pub(super) const GLSL_FCLAMP: u32 = 43;
pub(super) const GLSL_SCLAMP: u32 = 45;
pub(super) const GLSL_FMIX: u32 = 46;
pub(super) const GLSL_FMA: u32 = 50;

/// `GLSL.std.450`, its words.
const GLSL_STD_450: [u32; 4] = [0x4C53_4C47, 0x6474_732E, 0x3035_342E, 0];

/// `RADV.raw_desc`, its words: the patched driver's raw descriptors.
const RADV_RAW_DESC: [u32; 4] = [0x5644_4152, 0x7761_722E, 0x7365_645F, 0x63];
const RAW_DESC_UAV_LOAD: u32 = 4;
const RAW_DESC_UAV_STORE: u32 = 5;
/// The shape of the image in a raw descriptor's flags: a two- or a three-dimensional one.
const RAW_DESC_DIM_2D: u32 = 1;
const RAW_DESC_DIM_3D: u32 = 2;
/// A load or store of device scope: a load misses nothing another dispatch stored.
const RAW_DESC_FLAG_COHERENT: u32 = 1 << 18;

const _: () = assert!(std::mem::size_of::<Args>() == 128);

/// One compute entry under construction.
pub(super) struct K {
    pub(super) b: Builder,
    pub(super) t_bool: u32,
    pub(super) t_u32: u32,
    pub(super) t_i32: u32,
    pub(super) t_u64: u32,
    pub(super) t_f32: u32,
    pub(super) t_v2u: u32,
    pub(super) t_v3u: u32,
    pub(super) t_v4u: u32,
    pub(super) t_v3b: u32,
    pub(super) t_v3f: u32,
    pub(super) t_v4f: u32,
    pub(super) p_pc_u32: u32,
    pub(super) p_pc_u64: u32,
    pub(super) p_pc_f32: u32,
    t_void: u32,
    t_v4i: u32,
    pub(super) t_v8u: u32,
    p_mem_u32: u32,
    p_mem_f32: u32,
    p_mem_v4f: u32,
    glsl: u32,
    raw: u32,
    flags: u32,
    three_d: bool,
    args: u32,
    gid: u32,
    /// The entry point's first block.
    pub(super) entry: u32,
}

impl K {
    /// An entry of `local` threads a group that takes [`Args`]: an image of the shape `dim` (of
    /// `vk::retile::spv`: `DIM_2D` or `DIM_3D`) through the record in them.
    pub(super) fn new(local: [u32; 3], dim: u32) -> Self {
        let three_d = dim == DIM_3D;
        let mut b = Builder::new();
        b.cap(CAP_SHADER);
        b.cap(CAP_INT64);
        b.cap(CAP_PHYSICAL_STORAGE_BUFFER_ADDRESSES);
        let glsl = b.ext_inst_import(&GLSL_STD_450);
        let raw = b.ext_inst_import(&RADV_RAW_DESC);
        b.memory_model(ADDR_PHYSICAL_STORAGE_BUFFER_64, MEM_GLSL450);
        let t_void = b.ty_void();
        let t_bool = b.ty_bool();
        let t_u32 = b.ty_uint(32);
        let t_i32 = b.ty_sint();
        let t_u64 = b.ty_uint(64);
        let t_f32 = b.ty_float();
        let t_v2u = b.ty_vec(t_u32, 2);
        let t_v3u = b.ty_vec(t_u32, 3);
        let t_v4u = b.ty_vec(t_u32, 4);
        let t_v8u = b.ty_vec(t_u32, 8);
        let t_v4i = b.ty_vec(t_i32, 4);
        let t_v3b = b.ty_vec(t_bool, 3);
        let t_v3f = b.ty_vec(t_f32, 3);
        let t_v4f = b.ty_vec(t_f32, 4);
        // The record (eight words), the size, the cells, the copy's place, the cap, the share, the
        // level, the most, the points.
        let t_block = b.ty_struct(&[
            t_u32, t_u32, t_u32, t_u32, t_u32, t_u32, t_u32, t_u32, t_u32, t_u32, t_u32, t_u64, t_u64, t_f32, t_f32,
            t_f32, t_f32, t_u64, t_u64, t_u32, t_u32, t_u32, t_u32, t_u32, t_u32, t_u32, t_u32,
        ]);
        b.decorate(t_block, DEC_BLOCK, &[]);
        for (k, offset) in [0u32, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 48, 56, 64, 68, 72, 76, 80, 88, 96, 100, 104, 108, 112, 116, 120, 124].into_iter().enumerate() {
            b.member_decorate(t_block, k as u32, DEC_OFFSET, &[offset]);
        }
        let p_block = b.ty_ptr(SC_PUSH_CONSTANT, t_block);
        let p_pc_u32 = b.ty_ptr(SC_PUSH_CONSTANT, t_u32);
        let p_pc_u64 = b.ty_ptr(SC_PUSH_CONSTANT, t_u64);
        let p_pc_f32 = b.ty_ptr(SC_PUSH_CONSTANT, t_f32);
        let p_mem_u32 = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_u32);
        let p_mem_f32 = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_f32);
        let p_mem_v4f = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_v4f);
        let flags = b.const_u32(t_u32, (if three_d { RAW_DESC_DIM_3D } else { RAW_DESC_DIM_2D }) | RAW_DESC_FLAG_COHERENT);
        let args = b.global_var(p_block, SC_PUSH_CONSTANT);
        let p_gid = b.ty_ptr(SC_INPUT, t_v3u);
        let gid = b.global_var(p_gid, SC_INPUT);
        b.decorate(gid, DEC_BUILTIN, &[BUILTIN_GLOBAL_INVOCATION_ID]);
        let t_fn = b.ty_fn(t_void, &[]);
        let entry = b.id();
        let main = b.id();
        b.entry_point_main(EXEC_GL_COMPUTE, main, &[args, gid]);
        b.local_size(main, local[0], local[1], local[2]);
        b.inst(OP_FUNCTION, &[t_void, main, 0, t_fn]);
        b.inst(OP_LABEL, &[entry]);
        Self {
            b,
            t_bool,
            t_u32,
            t_i32,
            t_u64,
            t_f32,
            t_v2u,
            t_v3u,
            t_v4u,
            t_v3b,
            t_v3f,
            t_v4f,
            p_pc_u32,
            p_pc_u64,
            p_pc_f32,
            t_void,
            t_v4i,
            t_v8u,
            p_mem_u32,
            p_mem_f32,
            p_mem_v4f,
            glsl,
            raw,
            flags,
            three_d,
            args,
            gid,
            entry,
        }
    }

    pub(super) fn id(&mut self) -> u32 {
        self.b.id()
    }

    pub(super) fn label(&mut self, block: u32) {
        self.b.inst(OP_LABEL, &[block]);
    }

    /// The entry point ends here: a thread that is done with its work returns.
    pub(super) fn leave(&mut self) {
        self.b.inst(OP_RETURN, &[]);
    }

    /// A block of its own runs where `cond` holds (it ends by returning); the id of the block after it.
    pub(super) fn block(&mut self, cond: u32) -> u32 {
        let body = self.b.id();
        let merge = self.b.id();
        self.b.inst(OP_SELECTION_MERGE, &[merge, 0]);
        self.b.inst(OP_BRANCH_CONDITIONAL, &[cond, body, merge]);
        self.b.inst(OP_LABEL, &[body]);
        merge
    }

    /// The block opened by [`K::block`] is done: on to the block after it.
    pub(super) fn close(&mut self, merge: u32) {
        self.b.inst(OP_BRANCH, &[merge]);
        self.b.inst(OP_LABEL, &[merge]);
    }

    pub(super) fn finish(mut self) -> Vec<u32> {
        self.b.inst(OP_RETURN, &[]);
        self.b.inst(OP_FUNCTION_END, &[]);
        self.b.finish()
    }

    pub(super) fn c(&mut self, v: u32) -> u32 {
        self.b.const_u32(self.t_u32, v)
    }

    pub(super) fn f(&mut self, v: f32) -> u32 {
        self.b.const_u32(self.t_f32, v.to_bits())
    }

    pub(super) fn s(&mut self, v: i32) -> u32 {
        self.b.const_u32(self.t_i32, v as u32)
    }

    pub(super) fn u64c(&mut self, v: u64) -> u32 {
        self.b.const_u64(self.t_u64, v)
    }

    pub(super) fn construct(&mut self, ty: u32, parts: &[u32]) -> u32 {
        self.b.op_res(OP_COMPOSITE_CONSTRUCT, ty, parts)
    }

    pub(super) fn part(&mut self, ty: u32, v: u32, k: u32) -> u32 {
        self.b.op_res(OP_COMPOSITE_EXTRACT, ty, &[v, k])
    }

    /// The first three of a vector of four floats.
    pub(super) fn xyz(&mut self, v: u32) -> u32 {
        self.b.op_res(79, self.t_v3f, &[v, v, 0, 1, 2])
    }

    pub(super) fn splat(&mut self, v: u32) -> u32 {
        self.construct(self.t_v3f, &[v, v, v])
    }

    pub(super) fn splat4(&mut self, v: u32) -> u32 {
        self.construct(self.t_v4f, &[v, v, v, v])
    }

    pub(super) fn splat_u(&mut self, v: u32) -> u32 {
        self.construct(self.t_v3u, &[v, v, v])
    }

    pub(super) fn f_bin(&mut self, op: u16, ty: u32, a: u32, b: u32) -> u32 {
        self.b.op_res(op, ty, &[a, b])
    }

    pub(super) fn i_bin(&mut self, op: u16, ty: u32, a: u32, b: u32) -> u32 {
        self.b.op_res(op, ty, &[a, b])
    }

    /// A comparison: of the type `ty`, a bool or a vector of them.
    pub(super) fn cmp(&mut self, op: u16, ty: u32, a: u32, b: u32) -> u32 {
        self.b.op_res(op, ty, &[a, b])
    }

    /// Either of two answers.
    pub(super) fn either(&mut self, a: u32, b: u32) -> u32 {
        self.b.op_res(OP_LOGICAL_OR, self.t_bool, &[a, b])
    }

    pub(super) fn u_to_f(&mut self, v: u32) -> u32 {
        self.b.op_res(OP_CONVERT_U_TO_F, self.t_f32, &[v])
    }

    /// The larger of two floats (of the type `ty`), 0 where either is no number.
    pub(super) fn max(&mut self, ty: u32, a: u32, b: u32) -> u32 {
        self.glsl(ty, GLSL_FMAX, &[a, b])
    }

    pub(super) fn glsl(&mut self, ty: u32, instruction: u32, args: &[u32]) -> u32 {
        let mut words = vec![self.glsl, instruction];
        words.extend_from_slice(args);
        self.b.op_res(OP_EXT_INST, ty, &words)
    }

    /// Between two colours: `part` of the way from `a` to `b` (0: `a`, 1: `b`).
    pub(super) fn mix(&mut self, a: u32, b: u32, part: u32) -> u32 {
        let part = self.splat(part);
        self.glsl(self.t_v3f, GLSL_FMIX, &[a, b, part])
    }

    pub(super) fn select(&mut self, ty: u32, cond: u32, yes: u32, no: u32) -> u32 {
        self.b.op_res(OP_SELECT, ty, &[cond, yes, no])
    }

    /// An instruction of `GLSL.std.450` of the type `ty` (a float), its answer already named `to`.
    pub(super) fn glsl_to(&mut self, ty: u32, to: u32, instruction: u32, args: &[u32]) {
        let mut words = vec![ty, to, self.glsl, instruction];
        words.extend_from_slice(args);
        self.b.inst(OP_EXT_INST, &words);
    }

    /// The dot product of two colours.
    pub(super) fn dot(&mut self, a: u32, b: u32) -> u32 {
        self.b.op_res(148, self.t_f32, &[a, b])
    }

    /// `a * b + c` of four floats, in one rounding.
    pub(super) fn fma4(&mut self, a: u32, b: u32, c: u32) -> u32 {
        self.glsl(self.t_v4f, GLSL_FMA, &[a, b, c])
    }

    /// The smaller of two floats (of the type `ty`).
    pub(super) fn min(&mut self, ty: u32, a: u32, b: u32) -> u32 {
        self.glsl(ty, GLSL_FMIN, &[a, b])
    }

    /// The part of a float past its whole number.
    pub(super) fn fract(&mut self, v: u32) -> u32 {
        self.glsl(self.t_f32, GLSL_FRAC, &[v])
    }

    /// A colour times a float, part for part.
    pub(super) fn scaled(&mut self, colour: u32, by: u32) -> u32 {
        let by = self.splat(by);
        self.f_bin(OP_F_MUL, self.t_v3f, colour, by)
    }

    /// Whether a colour holds no number or an infinity: the exponent bits of any of its parts all set.
    pub(super) fn wild(&mut self, light: u32) -> u32 {
        let bits = self.b.op_res(OP_BITCAST, self.t_v3u, &[light]);
        let exponent = self.c(0x7f80_0000);
        let exponents = self.splat_u(exponent);
        let set = self.i_bin(OP_BITWISE_AND, self.t_v3u, bits, exponents);
        let all = self.cmp(OP_I_EQUAL, self.t_v3b, set, exponents);
        self.b.op_res(OP_ANY, self.t_bool, &[all])
    }

    /// The light of a colour.
    pub(super) fn luma(&mut self, c: u32) -> u32 {
        let r = self.f(0.2126);
        let g = self.f(0.7152);
        let b = self.f(0.0722);
        let weights = self.construct(self.t_v3f, &[r, g, b]);
        let product = self.f_bin(OP_F_MUL, self.t_v3f, c, weights);
        let x = self.part(self.t_f32, product, 0);
        let y = self.part(self.t_f32, product, 1);
        let z = self.part(self.t_f32, product, 2);
        let xy = self.f_bin(OP_F_ADD, self.t_f32, x, y);
        self.f_bin(OP_F_ADD, self.t_f32, xy, z)
    }

    /// The strongest colour of a colour.
    pub(super) fn peak(&mut self, c: u32) -> u32 {
        let r = self.part(self.t_f32, c, 0);
        let g = self.part(self.t_f32, c, 1);
        let b = self.part(self.t_f32, c, 2);
        let gb = self.max(self.t_f32, g, b);
        self.max(self.t_f32, r, gb)
    }

    /// A colour kept as R9G9B9E5 in a 32-bit word.
    pub(super) fn unpack(&mut self, word: u32) -> u32 {
        let all = self.c(511);
        let nine = self.c(9);
        let eight = self.c(18);
        let r = self.i_bin(OP_BITWISE_AND, self.t_u32, word, all);
        let g = self.i_bin(OP_SHIFT_RIGHT_LOGICAL, self.t_u32, word, nine);
        let g = self.i_bin(OP_BITWISE_AND, self.t_u32, g, all);
        let b = self.i_bin(OP_SHIFT_RIGHT_LOGICAL, self.t_u32, word, eight);
        let b = self.i_bin(OP_BITWISE_AND, self.t_u32, b, all);
        let top = self.c(27);
        let e = self.i_bin(OP_SHIFT_RIGHT_LOGICAL, self.t_u32, word, top);
        let e = self.u_to_f(e);
        let bias = self.f(24.0);
        let e = self.f_bin(OP_F_SUB, self.t_f32, e, bias);
        let scale = self.glsl(self.t_f32, GLSL_EXP2, &[e]);
        let r = self.u_to_f(r);
        let g = self.u_to_f(g);
        let b = self.u_to_f(b);
        let c = self.construct(self.t_v3f, &[r, g, b]);
        let scale = self.splat(scale);
        self.f_bin(OP_F_MUL, self.t_v3f, c, scale)
    }

    /// `exp2(24 - e)`: what a mantissa of nine bits is worth under the exponent `e`.
    fn scale(&mut self, e: u32) -> u32 {
        let e = self.b.op_res(111, self.t_f32, &[e]);
        let bias = self.f(24.0);
        let e = self.f_bin(OP_F_SUB, self.t_f32, bias, e);
        self.glsl(self.t_f32, GLSL_EXP2, &[e])
    }

    /// A colour as R9G9B9E5 in a 32-bit word, as the reference's `pack` does.
    pub(super) fn pack(&mut self, c: u32) -> u32 {
        let zero = self.f(0.0);
        let most = self.f(65408.0);
        let low = self.splat(zero);
        let high = self.splat(most);
        let c = self.glsl(self.t_v3f, GLSL_FCLAMP, &[c, low, high]);
        let top = self.peak(c);
        let least = self.f(1e-9);
        let top = self.max(self.t_f32, top, least);
        let log = self.glsl(self.t_f32, GLSL_LOG2, &[top]);
        let log = self.glsl(self.t_f32, GLSL_FLOOR, &[log]);
        let e = self.b.op_res(OP_CONVERT_F_TO_S, self.t_i32, &[log]);
        let sixteen = self.s(16);
        let e = self.i_bin(OP_IADD, self.t_i32, e, sixteen);
        let none = self.s(0);
        let last = self.s(31);
        let below = self.cmp(OP_S_LESS_THAN, self.t_bool, e, none);
        let e = self.select(self.t_i32, below, none, e);
        let above = self.cmp(OP_S_GREATER_THAN, self.t_bool, e, last);
        let e = self.select(self.t_i32, above, last, e);
        let scale = self.scale(e);
        // A mantissa that would not fit rounds up into the next exponent.
        let one = self.s(1);
        let up = self.i_bin(OP_IADD, self.t_i32, e, one);
        let too_far = self.cmp(OP_S_GREATER_THAN, self.t_bool, up, last);
        let up = self.select(self.t_i32, too_far, last, up);
        let scale_up = self.scale(up);
        let reaches = self.f(511.5);
        let top_scale = self.f_bin(OP_F_MUL, self.t_f32, top, scale);
        let bump = self.cmp(OP_F_ORD_GREATER_THAN_EQUAL, self.t_bool, top_scale, reaches);
        let e = self.select(self.t_i32, bump, up, e);
        let scale = self.select(self.t_f32, bump, scale_up, scale);
        let scale = self.splat(scale);
        let mant = self.f_bin(OP_F_MUL, self.t_v3f, c, scale);
        let half = self.f(0.5);
        let half = self.splat(half);
        let mant = self.f_bin(OP_F_ADD, self.t_v3f, mant, half);
        let mant = self.b.op_res(OP_CONVERT_F_TO_U, self.t_v3u, &[mant]);
        let full = self.c(511);
        let full = self.splat_u(full);
        let mant = self.glsl(self.t_v3u, GLSL_UMIN, &[mant, full]);
        let r = self.part(self.t_u32, mant, 0);
        let g = self.part(self.t_u32, mant, 1);
        let b = self.part(self.t_u32, mant, 2);
        let nine = self.c(9);
        let eight = self.c(18);
        let g = self.i_bin(OP_SHIFT_LEFT_LOGICAL, self.t_u32, g, nine);
        let b = self.i_bin(OP_SHIFT_LEFT_LOGICAL, self.t_u32, b, eight);
        let e = self.b.op_res(OP_BITCAST, self.t_u32, &[e]);
        let top = self.c(27);
        let e = self.i_bin(OP_SHIFT_LEFT_LOGICAL, self.t_u32, e, top);
        let be = self.i_bin(OP_BITWISE_OR, self.t_u32, b, e);
        let gbe = self.i_bin(OP_BITWISE_OR, self.t_u32, g, be);
        self.i_bin(OP_BITWISE_OR, self.t_u32, r, gbe)
    }

    pub(super) fn arg_u32(&mut self, k: u32) -> u32 {
        let index = self.c(k);
        let at = self.b.op_res(OP_ACCESS_CHAIN, self.p_pc_u32, &[self.args, index]);
        self.b.op_res(OP_LOAD, self.t_u32, &[at])
    }

    pub(super) fn arg_u64(&mut self, k: u32) -> u32 {
        let index = self.c(k);
        let at = self.b.op_res(OP_ACCESS_CHAIN, self.p_pc_u64, &[self.args, index]);
        self.b.op_res(OP_LOAD, self.t_u64, &[at])
    }

    pub(super) fn arg_f32(&mut self, k: u32) -> u32 {
        let index = self.c(k);
        let at = self.b.op_res(OP_ACCESS_CHAIN, self.p_pc_f32, &[self.args, index]);
        self.b.op_res(OP_LOAD, self.t_f32, &[at])
    }

    /// The thread's place in the dispatch: `x`, `y` or `z`.
    pub(super) fn gid(&mut self, k: u32) -> u32 {
        let t_v3u = self.t_v3u;
        let id = self.b.op_res(OP_LOAD, t_v3u, &[self.gid]);
        self.part(self.t_u32, id, k)
    }

    /// The image the dispatch is about: the texture's record the title's program bound, as the
    /// card takes it in a raw descriptor.
    pub(super) fn image(&mut self) -> u32 {
        let mut words = [0u32; 8];
        for (k, word) in words.iter_mut().enumerate() {
            *word = self.arg_u32(k as u32);
        }
        let t_v8u = self.t_v8u;
        self.construct(t_v8u, &words)
    }

    /// The texel at `coord` (two or three places, as the image has dimensions), its words as floats.
    pub(super) fn read(&mut self, image: u32, coord: u32) -> u32 {
        let coords = self.coords(coord);
        let lod = self.s(0);
        let (raw, flags, t_v4f) = (self.raw, self.flags, self.t_v4f);
        self.b.op_res(OP_EXT_INST, t_v4f, &[raw, RAW_DESC_UAV_LOAD, flags, image, coords, lod])
    }

    /// The words of a texel read (or to write): a colour of floats seen as four 32-bit words.
    pub(super) fn words(&mut self, texel: u32) -> u32 {
        let t_v4u = self.t_v4u;
        self.b.op_res(OP_BITCAST, t_v4u, &[texel])
    }

    /// Four 32-bit words as the texel a store takes.
    pub(super) fn texel(&mut self, words: u32) -> u32 {
        let t_v4f = self.t_v4f;
        self.b.op_res(OP_BITCAST, t_v4f, &[words])
    }

    pub(super) fn write(&mut self, image: u32, coord: u32, texel: u32) {
        let coords = self.coords(coord);
        let lod = self.s(0);
        let result = self.b.id();
        let (raw, flags, t_void) = (self.raw, self.flags, self.t_void);
        self.b.inst(OP_EXT_INST, &[t_void, result, raw, RAW_DESC_UAV_STORE, flags, image, coords, lod, texel]);
    }

    /// `coord` (unsigned places) as the four signed places a raw descriptor takes.
    fn coords(&mut self, coord: u32) -> u32 {
        let t_i32 = self.t_i32;
        let x = self.part(self.t_u32, coord, 0);
        let y = self.part(self.t_u32, coord, 1);
        let x = self.b.op_res(OP_BITCAST, t_i32, &[x]);
        let y = self.b.op_res(OP_BITCAST, t_i32, &[y]);
        let zero_i = self.s(0);
        if self.three_d {
            let z = self.part(self.t_u32, coord, 2);
            let z = self.b.op_res(OP_BITCAST, t_i32, &[z]);
            self.construct(self.t_v4i, &[x, y, z, zero_i])
        } else {
            self.construct(self.t_v4i, &[x, y, zero_i, zero_i])
        }
    }

    /// `base + index * scale`, in bytes.
    pub(super) fn offset(&mut self, base: u32, index: u32, scale: u64) -> u32 {
        let index = self.b.op_res(OP_UCONVERT, self.t_u64, &[index]);
        let scale = self.u64c(scale);
        let bytes = self.b.op_res(OP_IMUL, self.t_u64, &[index, scale]);
        self.b.op_res(OP_IADD, self.t_u64, &[base, bytes])
    }

    pub(super) fn add64(&mut self, a: u32, b: u32) -> u32 {
        self.b.op_res(OP_IADD, self.t_u64, &[a, b])
    }

    fn address(&mut self, at: u32, pointer: u32) -> u32 {
        self.b.op_res(OP_CONVERT_UTOPTR, pointer, &[at])
    }

    pub(super) fn load_v4f(&mut self, at: u32) -> u32 {
        let at = self.address(at, self.p_mem_v4f);
        let t_v4f = self.t_v4f;
        self.b.op_res(OP_LOAD, t_v4f, &[at, MEM_ACCESS_ALIGNED, 4])
    }

    pub(super) fn load_f32(&mut self, at: u32) -> u32 {
        let at = self.address(at, self.p_mem_f32);
        let t_f32 = self.t_f32;
        self.b.op_res(OP_LOAD, t_f32, &[at, MEM_ACCESS_ALIGNED, 4])
    }

    pub(super) fn store_v4f(&mut self, at: u32, value: u32) {
        let at = self.address(at, self.p_mem_v4f);
        self.b.inst(OP_STORE, &[at, value, MEM_ACCESS_ALIGNED, 4]);
    }

    pub(super) fn store_u32(&mut self, at: u32, value: u32) {
        let at = self.address(at, self.p_mem_u32);
        self.b.inst(OP_STORE, &[at, value, MEM_ACCESS_ALIGNED, 4]);
    }

    pub(super) fn store_f32(&mut self, at: u32, value: u32) {
        let at = self.address(at, self.p_mem_f32);
        self.b.inst(OP_STORE, &[at, value, MEM_ACCESS_ALIGNED, 4]);
    }
}
