//! Card tests need the patched RADV: run with `--ignored --test-threads=1`.

mod common;

use common::*;
use pengvin_shader::gfx10::exec::Program;
use pengvin_shader::harness::asm::Arg;
use pengvin_shader::harness::dispatch::{self, PAGE, Shadow};
use pengvin_shader::native::ComputeIo;
use pengvin_shader::{RayNodes, ShaderOptions, ShaderStage, Target, translate_gfx10_to_spirv};

const BASE: u64 = 0x10_0000_0000;
const RAYS: u64 = BASE;
const OUT: u64 = BASE + 0x4_0000;
const COUNTER: u64 = BASE + 0x8_0000;
const STRUCTURES: u64 = BASE + 0x40_0000;
const CASE_SPAN: u64 = 8 << 20;
const STRUCTURE_STRIDE: u64 = 0x4_0000;
const TLAS_SLOTS: u64 = 4;

const RECORD_BYTES: u64 = 256;
const WALK_DWORDS: u32 = 32;

const LANES: u32 = 64;
const USER_SGPRS: u32 = 16;
const IO: ComputeIo = ComputeIo {
    rsrc2: (USER_SGPRS << 1) | (1 << 7) | (32 << 15), // 16 user SGPRs, tgid_x in s16, 16 KiB LDS
    threads: [LANES, 1, 1],
};
const VGPRS: u16 = 160;

/// Stack marker a walk pushes when it enters a BLAS, popped to return to the TLAS.
const RET: u32 = 0xffff_fffe;
/// The console TLAS's root: box32 node 1, right after the 64-byte header.
const TLAS_ROOT: u32 = (1 << 3) | 5;
const KIND_INSTANCE: u32 = 6;
/// `RAY_FLAG`-free console walks accept every opaque candidate; with a callback a non-opaque
/// candidate is committed when its `PrimitiveIndex` is even.
fn callback_accepts(prim: u32) -> bool {
    prim & 1 == 0
}

#[derive(Clone)]
struct Instance {
    /// `None`: the instance names title memory where no BLAS was built.
    blas: Option<usize>,
    transform: [[f32; 4]; 3],
    id: u32,
    mask: u8,
}

#[derive(Clone)]
struct Scene {
    blases: Vec<BlasSpec>,
    instances: Vec<Instance>,
}

#[derive(Clone)]
struct Placement {
    tlas: u64,
    blases: Vec<u64>,
    unbuilt: u64,
}

impl Placement {
    fn new(region: u64, slot: u64, blas_count: usize) -> Self {
        let base = STRUCTURES + region * CASE_SPAN;
        let tlas = base + slot * STRUCTURE_STRIDE;
        let first = base + (TLAS_SLOTS + slot * 8) * STRUCTURE_STRIDE;
        let blases = (0..blas_count).map(|k| first + k as u64 * STRUCTURE_STRIDE).collect();
        Self { tlas, blases, unbuilt: first + 7 * STRUCTURE_STRIDE }
    }

    fn blas_va(&self, inst: &Instance) -> u64 {
        inst.blas.map_or(self.unbuilt, |b| self.blases[b])
    }
}

fn transform_aabb(m: &[[f32; 4]; 3], lo: [f32; 3], hi: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let mut out = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for c in 0..8 {
        let p = [
            if c & 1 == 0 { lo[0] } else { hi[0] },
            if c & 2 == 0 { lo[1] } else { hi[1] },
            if c & 4 == 0 { lo[2] } else { hi[2] },
        ];
        for r in 0..3 {
            let v = m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3];
            // Widen by an ulp-scale margin so f32 rounding never cuts a box the ray touches.
            let pad = v.abs() * 1e-5 + 1e-5;
            out.0[r] = out.0[r].min(v - pad);
            out.1[r] = out.1[r].max(v + pad);
        }
    }
    out
}

fn blas_bounds(blas: &BlasSpec) -> ([f32; 3], [f32; 3]) {
    let mut b = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for g in &blas.geoms {
        for t in &g.tris {
            b = union_bounds(b, tri_bounds(t));
        }
    }
    b
}

fn put(bytes: &mut [u8], at: usize, w: u32) {
    bytes[at..at + 4].copy_from_slice(&w.to_le_bytes());
}

fn putf(bytes: &mut [u8], at: usize, f: f32) {
    put(bytes, at, f.to_bits());
}

fn build_console_tlas(scene: &Scene, consoles: &[ConsoleBvh4], place: &Placement) -> Vec<u8> {
    let n = scene.instances.len();
    let boxes_max = n.max(1);
    let first_leaf = (HEADER_SIZE_TLAS + boxes_max * 128).next_multiple_of(128);
    let mut bytes = vec![0u8; first_leaf + n * 128];
    let mut leaves = Vec::with_capacity(n);
    for (i, inst) in scene.instances.iter().enumerate() {
        let at = first_leaf + i * 128;
        for (r, row) in inst.transform.iter().enumerate() {
            for (c, &v) in row.iter().enumerate() {
                putf(&mut bytes, at + r * 16 + c * 4, v);
            }
        }
        let mask = if inst.blas.is_some() { inst.mask } else { 0 };
        put(&mut bytes, at + 0x30, (inst.id & 0x00ff_ffff) | (u32::from(mask) << 24));
        put(&mut bytes, at + 0x34, 0);
        let root = inst.blas.map_or(NODE_PTR_INVALID_U32, |b| consoles[b].root_ptr);
        put(&mut bytes, at + 0x38, root & 0x3fff_ffff);
        put(&mut bytes, at + 0x3c, (place.blas_va(inst) >> 8) as u32);
        let inv = invert_affine_3x4(&inst.transform);
        for (r, row) in inv.iter().enumerate() {
            putf(&mut bytes, at + 0x40 + r * 4, row[3] as f32);
            for (c, &v) in row[..3].iter().enumerate() {
                putf(&mut bytes, at + 0x4c + r * 12 + c * 4, v as f32);
            }
        }
        put(&mut bytes, at + 0x70, i as u32);
        let bounds = inst.blas.map_or(([0.0; 3], [0.0; 3]), |b| {
            let (lo, hi) = blas_bounds(&scene.blases[b]);
            transform_aabb(&inst.transform, lo, hi)
        });
        leaves.push((((at / 64) as u32) << 3 | KIND_INSTANCE, bounds));
    }

    let mut next_box = 1usize;
    type Bounded = (u32, ([f32; 3], [f32; 3]));
    fn node(bytes: &mut [u8], next_box: &mut usize, items: &[Bounded]) -> Bounded {
        let at = 64 + (*next_box - 1) * 128;
        *next_box += 1;
        let chunks: Vec<&[Bounded]> = if items.len() <= 4 {
            items.chunks(1).collect()
        } else {
            let per = items.len().div_ceil(4);
            items.chunks(per).collect()
        };
        let mut total = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        let mut children = Vec::new();
        for ch in chunks {
            let c = if ch.len() == 1 { ch[0] } else { node(bytes, next_box, ch) };
            total = union_bounds(total, c.1);
            children.push(c);
        }
        for i in 0..4 {
            let (ptr, (lo, hi)) = children.get(i).copied().unwrap_or((MISS, ([0.0; 3], [0.0; 3])));
            put(bytes, at + i * 4, ptr);
            for c in 0..3 {
                putf(bytes, at + 16 + i * 24 + c * 4, lo[c]);
                putf(bytes, at + 16 + i * 24 + 12 + c * 4, hi[c]);
            }
        }
        ((((at / 64) as u32) << 3) | 5, total)
    }
    let (root, _) = node(&mut bytes, &mut next_box, &leaves);
    assert_eq!(root, TLAS_ROOT, "the root box sits at node 1");
    assert!(64 + (next_box - 1) * 128 <= first_leaf, "box tree overruns the leaves");

    put(&mut bytes, 0x00, HEADER_VERSION_TLAS);
    let last_node = (bytes.len() / 64 - 1) as u32;
    put(&mut bytes, 0x04, last_node);
    put(&mut bytes, 0x0c, n as u32);
    put(&mut bytes, 0x30, TLAS_ROOT);
    put(&mut bytes, 0x34, first_leaf as u32);
    bytes
}

const HEADER_SIZE_TLAS: usize = 64;
const HEADER_VERSION_TLAS: u32 = 6;
const NODE_PTR_INVALID_U32: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct Walk {
    tlas: u8,
    callback: bool,
}

/// Push layout: `s[0:1]` rays, `s[2:3]` output records, `s[4:5]` TLAS A, `s[6:7]` TLAS B,
/// `s[8:11]` the BVH descriptor (base 0: node pointers are absolute), `s12` ray count.
fn push_words(tlas: [u64; 2], rays: u32) -> [u32; 64] {
    let mut p = [0u32; 64];
    p[0] = RAYS as u32;
    p[1] = (RAYS >> 32) as u32;
    p[2] = OUT as u32;
    p[3] = (OUT >> 32) as u32;
    p[4] = tlas[0] as u32;
    p[5] = (tlas[0] >> 32) as u32;
    p[6] = tlas[1] as u32;
    p[7] = (tlas[1] >> 32) as u32;
    p[8..12].copy_from_slice(&TITLE_BVH_DESC);
    p[12] = rays;
    p
}

const S_CBRANCH_EXECNZ: u32 = 0xbf89_0000;
const OFF: u32 = 0x7d;

fn vgpr(n: u8) -> u32 {
    256 + u32::from(n)
}

impl Asm {
    fn gload(&mut self, op: u32, vdst: u8, vaddr: u8, saddr: u32, offset: u32) {
        self.raw(&[0xdc00_8000 | (op << 18) | (offset & 0xfff), (u32::from(vdst) << 24) | (saddr << 16) | u32::from(vaddr)]);
    }

    fn gstore(&mut self, op: u32, vaddr: u8, vdata: u8, saddr: u32, offset: u32) {
        self.raw(&[0xdc00_8000 | (op << 18) | (offset & 0xfff), (saddr << 16) | (u32::from(vdata) << 8) | u32::from(vaddr)]);
    }

    /// `v_add_co_u32 vdst, vcc, src0, src1` (VOP3b).
    fn add_co(&mut self, vdst: u8, src0: u32, src1: u32) {
        self.raw(&[0xd400_0000 | (0x30f << 16) | (u32::from(VCC) << 8) | u32::from(vdst), (src1 << 9) | src0]);
    }

    fn mov(&mut self, d: u8, s: Arg) {
        self.op("v_mov_b32", Some(Arg::V(d)), &[s]);
    }
}

const fn k(n: u16) -> Arg {
    Arg::Code(128 + n)
}

const GLOAD_DWORD: u32 = 0x0c;
const GLOAD_X4: u32 = 0x0e;
const GSTORE_DWORD: u32 = 0x1c;

fn assemble_program(walks: &[Walk]) -> Vec<u8> {
    let mut a = Asm::new();
    let l_exit = a.label();

    a.op("v_lshl_add_u32", Some(Arg::V(1)), &[Arg::S(16), k(6), Arg::V(0)]);
    a.op("v_cmp_gt_u32", None, &[Arg::S(12), Arg::V(1)]);
    a.op("s_and_b64", Some(Arg::S(EXEC)), &[Arg::S(EXEC), Arg::S(VCC)]);
    a.branch(S_CBRANCH_EXECZ, l_exit);
    a.op("s_mov_b64", Some(Arg::S(18)), &[Arg::S(EXEC)]);

    // World ray: v60..63 origin+tmax, v64..67 dir+tmin, v68..71 inv+active, v72..75 mask, flags.
    a.op("v_lshlrev_b32", Some(Arg::V(2)), &[k(6), Arg::V(1)]);
    for (q, reg) in [60u8, 64, 68, 72].into_iter().enumerate() {
        a.gload(GLOAD_X4, reg, 2, 0, 16 * q as u32);
    }
    a.op("v_lshlrev_b32", Some(Arg::V(76)), &[k(24), Arg::V(72)]);
    a.op("v_lshlrev_b32", Some(Arg::V(77)), &[k(2), Arg::V(0)]);
    a.mov(79, Arg::Lit(MISS));
    a.mov(35, Arg::Lit(0xfe));
    a.op("v_lshlrev_b32", Some(Arg::V(150)), &[k(8), Arg::V(1)]);

    for (w, walk) in walks.iter().enumerate() {
        emit_walk(&mut a, walk, w as u32 * WALK_DWORDS);
    }

    a.bind(l_exit);
    a.finish()
}

fn emit_walk(a: &mut Asm, walk: &Walk, rec: u32) {
    let t = walk.tlas;
    let (shr, lo) = (20u8, 22u8); // s[20:21] = TLAS >> 8, s[22:23] = TLAS & ~0xff
    let l_head = a.label();
    let l_not_box = a.label();
    let l_not_inst = a.label();
    let l_not_tri = a.label();
    let l_tri_skip = a.label();
    let l_no_pop = a.label();
    let l_no_ret = a.label();
    let l_after_cb = a.label();
    let l_store = a.label();
    let skips: Vec<usize> = (0..3).map(|_| a.label()).collect();

    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(18)]);
    a.op("s_lshr_b64", Some(Arg::S(shr)), &[Arg::S(t), k(8)]);
    a.op("s_and_b32", Some(Arg::S(lo)), &[Arg::S(t), Arg::Lit(0xffff_ff00)]);
    a.op("s_and_b32", Some(Arg::S(lo + 1)), &[Arg::S(t + 1), Arg::Lit(0xffff)]);

    // Loop state: v20:21 the structure walked (address >> 8), v22 the node, v23 tmax (the
    // committed t), v24..28 committed instance node, triangle node, u, v, facing; v29 flags;
    // v30/v31 the instance / triangle node being looked at; v32 the stack pointer;
    // v43..51 the ray in the structure walked (origin, dir, inverse dir).
    a.op("v_mov_b32", Some(Arg::V(20)), &[Arg::S(shr)]);
    a.op("v_mov_b32", Some(Arg::V(21)), &[Arg::S(shr + 1)]);
    a.mov(22, Arg::Lit(TLAS_ROOT));
    a.mov(23, Arg::V(63));
    for r in 24..=31u8 {
        a.mov(r, k(0));
    }
    for c in 0..3u8 {
        a.mov(43 + c, Arg::V(60 + c));
        a.mov(46 + c, Arg::V(64 + c));
        a.mov(49 + c, Arg::V(68 + c));
    }
    a.op("ds_write_b32", None, &[Arg::V(77), Arg::V(79)]);
    a.op("v_add_nc_u32", Some(Arg::V(32)), &[Arg::Lit(256), Arg::V(77)]);

    a.bind(l_head);
    a.op("v_lshlrev_b64", Some(Arg::V(40)), &[k(5), Arg::V(20)]);
    a.add_co(40, vgpr(40), vgpr(22));
    a.op("v_add_co_ci_u32", Some(Arg::V(41)), &[k(0), Arg::V(41)]);
    a.mov(42, Arg::V(23));
    a.raw(&[0xf19c_8f01, (2 << 16) | (52 << 8) | 40]); // image_bvh64_intersect_ray v[52:55], v[40:51], s[8:11]
    a.op("v_lshrrev_b32", Some(Arg::V(56)), &[k(3), Arg::V(22)]);
    a.op("v_and_b32", Some(Arg::V(57)), &[k(7), Arg::V(22)]);
    a.op("v_cmp_eq_u32", Some(Arg::S(26)), &[k(KIND_INSTANCE as u16), Arg::V(57)]);
    a.op("v_cndmask_b32", Some(Arg::V(30)), &[Arg::V(30), Arg::V(22), Arg::S(26)]);
    a.op("v_cndmask_b32", Some(Arg::V(31)), &[Arg::V(22), Arg::V(31), Arg::S(26)]);
    // v[58:59] = node address + 0x30; v84..87 its words +0x30..+0x3f.
    a.op("v_and_b32", Some(Arg::V(58)), &[Arg::Lit(0xffff_fff8), Arg::V(40)]);
    a.mov(59, Arg::V(41));
    a.op("v_lshlrev_b64", Some(Arg::V(58)), &[k(3), Arg::V(58)]);
    a.op("v_add_nc_u32", Some(Arg::V(58)), &[k(0x30), Arg::V(58)]);
    a.gload(GLOAD_X4, 84, 58, OFF, 0);
    a.op("v_and_b32", Some(Arg::V(88)), &[Arg::V(84), Arg::V(76)]);
    a.op("v_mul_i32_i24", Some(Arg::V(89)), &[k(0), Arg::V(84)]);
    a.op("v_and_or_b32", Some(Arg::V(90)), &[Arg::V(89), k(3), k(0)]);
    a.op("v_lshlrev_b32", Some(Arg::V(91)), &[k(2), Arg::V(90)]);
    a.op("v_bfi_b32", Some(Arg::V(29)), &[k(60), Arg::V(91), Arg::V(29)]);
    a.op("s_mov_b64", Some(Arg::S(24)), &[Arg::S(EXEC)]);

    a.op("v_and_b32", Some(Arg::V(92)), &[k(6), Arg::V(57)]);
    a.op("v_cmp_eq_u32", Some(Arg::S(28)), &[k(4), Arg::V(92)]);
    a.op("s_and_saveexec_b64", Some(Arg::S(30)), &[Arg::S(28)]);
    a.branch(S_CBRANCH_EXECZ, l_not_box);
    for (child, &skip) in [55u8, 54, 53].into_iter().zip(&skips) {
        a.op("v_cmp_ne_u32", None, &[Arg::Lit(MISS), Arg::V(child)]);
        a.op("s_and_saveexec_b64", Some(Arg::S(32)), &[Arg::S(VCC)]);
        a.branch(S_CBRANCH_EXECZ, skip);
        a.op("ds_write_b32", None, &[Arg::V(32), Arg::V(child)]);
        a.op("v_add_nc_u32", Some(Arg::V(32)), &[Arg::Lit(256), Arg::V(32)]);
        a.bind(skip);
        a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(32)]);
    }
    a.mov(22, Arg::V(52));
    a.bind(l_not_box);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(24)]);

    a.op("v_cmp_ne_u32", None, &[k(0), Arg::V(88)]);
    a.op("s_and_b64", Some(Arg::S(28)), &[Arg::S(26), Arg::S(VCC)]);
    a.op("s_and_b64", Some(Arg::S(EXEC)), &[Arg::S(EXEC), Arg::S(28)]);
    a.branch(S_CBRANCH_EXECZ, l_not_inst);
    a.mov(93, Arg::Lit(RET));
    a.op("ds_write_b32", None, &[Arg::V(32), Arg::V(93)]);
    a.op("v_add_nc_u32", Some(Arg::V(32)), &[Arg::Lit(256), Arg::V(32)]);
    // World-to-object: +0x40 translation (3), +0x4c 3x3 rows.
    a.gload(GLOAD_X4, 94, 58, OFF, 0x10); // tx ty tz m00
    a.gload(GLOAD_X4, 98, 58, OFF, 0x20); // m01 m02 m10 m11
    a.gload(GLOAD_X4, 102, 58, OFF, 0x30); // m12 m20 m21 m22
    let m = [[97u8, 98, 99], [100, 101, 102], [103, 104, 105]];
    let tr = [94u8, 95, 96];
    for r in 0..3 {
        a.op("v_fma_f32", Some(Arg::V(110)), &[Arg::V(m[r][2]), Arg::V(62), Arg::V(tr[r])]);
        a.op("v_fma_f32", Some(Arg::V(110)), &[Arg::V(m[r][1]), Arg::V(61), Arg::V(110)]);
        a.op("v_fma_f32", Some(Arg::V(43 + r as u8)), &[Arg::V(m[r][0]), Arg::V(60), Arg::V(110)]);
        a.op("v_mul_f32", Some(Arg::V(111)), &[Arg::V(m[r][2]), Arg::V(66)]);
        a.op("v_fma_f32", Some(Arg::V(111)), &[Arg::V(m[r][1]), Arg::V(65), Arg::V(111)]);
        a.op("v_fma_f32", Some(Arg::V(46 + r as u8)), &[Arg::V(m[r][0]), Arg::V(64), Arg::V(111)]);
        a.op("v_rcp_f32", Some(Arg::V(49 + r as u8)), &[Arg::V(46 + r as u8)]);
    }
    a.mov(20, Arg::V(87));
    a.mov(21, k(0));
    a.op("v_and_b32", Some(Arg::V(22)), &[Arg::Lit(0x3fff_ffff), Arg::V(86)]);
    a.bind(l_not_inst);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(24)]);
    a.op("s_andn2_b64", Some(Arg::S(30)), &[Arg::S(26), Arg::S(28)]);
    a.op("s_and_b64", Some(Arg::S(EXEC)), &[Arg::S(EXEC), Arg::S(30)]);
    a.mov(22, Arg::Lit(MISS));
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(24)]);

    a.op("v_cmp_gt_u32", Some(Arg::S(28)), &[k(4), Arg::V(57)]);
    a.op("s_and_b64", Some(Arg::S(EXEC)), &[Arg::S(EXEC), Arg::S(28)]);
    a.branch(S_CBRANCH_EXECZ, l_not_tri);
    a.op("v_rcp_f32", Some(Arg::V(106)), &[Arg::V(53)]);
    a.op("v_mul_f32", Some(Arg::V(107)), &[Arg::V(106), Arg::V(52)]);
    a.op("v_bfe_i32", Some(Arg::V(108)), &[Arg::V(29), k(2), k(2)]);
    a.op("v_cmp_ge_f32", Some(Arg::S(30)), &[Arg::V(107), Arg::V(67)]);
    a.op("v_cmp_lt_f32", None, &[Arg::V(107), Arg::V(23)]);
    a.op("s_and_b64", Some(Arg::S(VCC)), &[Arg::S(VCC), Arg::S(30)]);
    a.op("s_and_saveexec_b64", Some(Arg::S(32)), &[Arg::S(VCC)]);
    a.branch(S_CBRANCH_EXECZ, l_tri_skip);
    a.op("v_mul_f32", Some(Arg::V(109)), &[Arg::V(106), Arg::V(54)]);
    a.op("v_mul_f32", Some(Arg::V(112)), &[Arg::V(106), Arg::V(55)]);
    a.op("v_cmp_lt_f32", Some(Arg::S(34)), &[k(0), Arg::V(106)]);
    a.op("v_cndmask_b32", Some(Arg::V(113)), &[Arg::Lit(0xff), Arg::V(35), Arg::S(34)]);
    a.op("v_xor_b32", Some(Arg::V(114)), &[Arg::V(113), Arg::V(108)]);
    let commit = |a: &mut Asm| {
        a.mov(23, Arg::V(107));
        a.mov(24, Arg::V(30));
        a.mov(25, Arg::V(31));
        a.mov(26, Arg::V(109));
        a.mov(27, Arg::V(112));
        a.mov(28, Arg::V(114));
    };
    if walk.callback {
        a.op("v_and_or_b32", Some(Arg::V(115)), &[Arg::V(84), k(1), k(0)]);
        a.op("s_mov_b64", Some(Arg::S(36)), &[Arg::S(EXEC)]);
        a.op("v_cmpx_ne_u32", None, &[k(1), Arg::V(115)]);
        a.branch(S_CBRANCH_EXECZ, l_after_cb);
        a.op("v_lshrrev_b32", Some(Arg::V(116)), &[k(3), Arg::V(30)]);
        a.mov(117, k(0));
        a.op("v_lshlrev_b64", Some(Arg::V(116)), &[k(6), Arg::V(116)]);
        a.add_co(118, u32::from(lo), vgpr(116));
        a.op("v_mov_b32", Some(Arg::V(119)), &[Arg::S(lo + 1)]);
        a.gload(GLOAD_DWORD, 120, 118, OFF, 60); // the BLAS (>> 8)
        a.mov(121, k(0));
        a.op("v_lshlrev_b64", Some(Arg::V(122)), &[k(8), Arg::V(120)]);
        a.op("v_lshrrev_b32", Some(Arg::V(124)), &[k(3), Arg::V(31)]);
        a.mov(125, k(0));
        a.op("v_lshlrev_b64", Some(Arg::V(124)), &[k(6), Arg::V(124)]);
        a.add_co(124, vgpr(122), vgpr(124));
        a.mov(125, Arg::V(123));
        a.gload(GLOAD_DWORD, 126, 124, OFF, 52); // PrimitiveIndex
        a.op("v_and_b32", Some(Arg::V(127)), &[k(1), Arg::V(126)]);
        a.op("v_cmp_eq_u32", Some(Arg::S(38)), &[k(0), Arg::V(127)]);
        a.op("v_cndmask_b32", Some(Arg::V(23)), &[Arg::V(23), Arg::V(107), Arg::S(38)]);
        a.op("v_cndmask_b32", Some(Arg::V(24)), &[Arg::V(24), Arg::V(30), Arg::S(38)]);
        a.op("v_cndmask_b32", Some(Arg::V(25)), &[Arg::V(25), Arg::V(31), Arg::S(38)]);
        a.op("v_cndmask_b32", Some(Arg::V(26)), &[Arg::V(26), Arg::V(109), Arg::S(38)]);
        a.op("v_cndmask_b32", Some(Arg::V(27)), &[Arg::V(27), Arg::V(112), Arg::S(38)]);
        a.op("v_cndmask_b32", Some(Arg::V(28)), &[Arg::V(28), Arg::V(114), Arg::S(38)]);
        a.bind(l_after_cb);
        a.op("s_or_b64", Some(Arg::S(EXEC)), &[Arg::S(EXEC), Arg::S(36)]);
        a.op("v_cmp_eq_u32", None, &[k(1), Arg::V(115)]);
        a.op("s_and_saveexec_b64", Some(Arg::S(38)), &[Arg::S(VCC)]);
        commit(a);
        a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(38)]);
    } else {
        commit(a);
    }
    a.bind(l_tri_skip);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(32)]);
    a.mov(22, Arg::Lit(MISS));
    a.bind(l_not_tri);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(24)]);

    a.op("v_cmp_eq_u32", None, &[Arg::Lit(MISS), Arg::V(22)]);
    a.op("s_and_saveexec_b64", Some(Arg::S(28)), &[Arg::S(VCC)]);
    a.branch(S_CBRANCH_EXECZ, l_no_pop);
    a.op("v_add_nc_u32", Some(Arg::V(32)), &[Arg::Lit((-256i32) as u32), Arg::V(32)]);
    a.op("ds_read_b32", Some(Arg::V(22)), &[Arg::V(32)]);
    a.op("v_cmp_eq_u32", None, &[Arg::Lit(RET), Arg::V(22)]);
    a.op("s_and_saveexec_b64", Some(Arg::S(30)), &[Arg::S(VCC)]);
    a.branch(S_CBRANCH_EXECZ, l_no_ret);
    a.op("v_mov_b32", Some(Arg::V(20)), &[Arg::S(shr)]);
    a.op("v_mov_b32", Some(Arg::V(21)), &[Arg::S(shr + 1)]);
    for c in 0..3u8 {
        a.mov(43 + c, Arg::V(60 + c));
        a.mov(46 + c, Arg::V(64 + c));
        a.mov(49 + c, Arg::V(68 + c));
    }
    a.op("v_add_nc_u32", Some(Arg::V(32)), &[Arg::Lit((-256i32) as u32), Arg::V(32)]);
    a.op("ds_read_b32", Some(Arg::V(22)), &[Arg::V(32)]);
    a.bind(l_no_ret);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(30)]);
    a.bind(l_no_pop);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(28)]);

    a.op("v_cmp_ne_u32", None, &[Arg::Lit(MISS), Arg::V(22)]);
    a.op("s_and_b64", Some(Arg::S(EXEC)), &[Arg::S(EXEC), Arg::S(VCC)]);
    a.branch(S_CBRANCH_EXECNZ, l_head);

    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(18)]);
    for r in [130u8, 131, 132, 133, 134, 135] {
        a.mov(r, k(0));
    }
    for r in 136..148u8 {
        a.mov(r, k(0));
    }
    a.op("v_cmp_ne_u32", None, &[k(0), Arg::V(24)]);
    a.op("s_and_saveexec_b64", Some(Arg::S(28)), &[Arg::S(VCC)]);
    a.branch(S_CBRANCH_EXECZ, l_store);
    // Instance node: s[22:23] + (v24 >> 3) * 64.
    a.op("v_lshrrev_b32", Some(Arg::V(160 - 4)), &[k(3), Arg::V(24)]);
    emit_post_loop(a, lo);
    a.bind(l_store);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(18)]);
    for (j, r) in [24u8, 23, 130, 131, 132, 133].into_iter().enumerate() {
        a.gstore(GSTORE_DWORD, 150, r, 2, (rec + j as u32) * 4);
    }
    for j in 0..12u32 {
        a.gstore(GSTORE_DWORD, 150, 136 + j as u8, 2, (rec + 8 + j) * 4);
    }
}

/// The committed hit's attributes, read as the title reads them: through the instance node at
/// `s[lo:lo+1] + (v24 >> 3) * 64` and the triangle node at `(blas >> 8 << 8) + (v25 >> 3) * 64`.
/// Leaves v130 InstanceID, v131 InstanceIndex, v132 GeometryIndex, v133 PrimitiveIndex,
/// v136..147 the object-to-world rows.
fn emit_post_loop(a: &mut Asm, lo: u8) {
    a.mov(157, k(0));
    a.op("v_lshlrev_b64", Some(Arg::V(156)), &[k(6), Arg::V(156)]);
    a.add_co(152, u32::from(lo), vgpr(156));
    a.op("v_mov_b32", Some(Arg::V(153)), &[Arg::S(lo + 1)]);
    a.gload(GLOAD_DWORD, 130, 152, OFF, 48); // InstanceID | mask << 24
    a.gload(GLOAD_DWORD, 131, 152, OFF, 112); // InstanceIndex
    a.gload(GLOAD_X4, 136, 152, OFF, 0); // ObjToWorld row 0
    a.gload(GLOAD_X4, 140, 152, OFF, 16); // row 1
    a.gload(GLOAD_X4, 144, 152, OFF, 32); // row 2
    a.gload(GLOAD_DWORD, 154, 152, OFF, 60); // the BLAS (>> 8)
    a.mov(155, k(0));
    a.op("v_lshlrev_b64", Some(Arg::V(158)), &[k(8), Arg::V(154)]);
    a.op("v_lshrrev_b32", Some(Arg::V(156)), &[k(3), Arg::V(25)]);
    a.mov(157, k(0));
    a.op("v_lshlrev_b64", Some(Arg::V(156)), &[k(6), Arg::V(156)]);
    a.add_co(156, vgpr(158), vgpr(156));
    a.mov(157, Arg::V(159));
    a.gload(GLOAD_DWORD, 132, 156, OFF, 48); // GeometryIndex << 8 | flags
    a.gload(GLOAD_DWORD, 133, 156, OFF, 52); // PrimitiveIndex
    a.op("v_and_b32", Some(Arg::V(130)), &[Arg::Lit(0x00ff_ffff), Arg::V(130)]);
    a.op("v_lshrrev_b32", Some(Arg::V(132)), &[k(8), Arg::V(132)]);
}

fn shader_options(target: Target) -> ShaderOptions {
    ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        vgprs: VGPRS,
        workgroup_size: IO.threads,
        lds_bytes: IO.lds_bytes(),
        user_sgpr_count: USER_SGPRS as u8,
        compute_rsrc2: IO.rsrc2,
        target,
        rq_null_tlas_counter: Some(COUNTER),
        ..ShaderOptions::default()
    }
}

fn structures_target() -> Target {
    Target { ray_nodes: RayNodes::Structures, ..Target::default() }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Hit {
    t: f32,
    instance_id: u32,
    instance_index: u32,
    geometry: u32,
    primitive: u32,
    object_to_world: [f32; 12],
}

fn decode(record: &[u32]) -> Option<Hit> {
    (record[0] != 0).then(|| Hit {
        t: f32::from_bits(record[1]),
        instance_id: record[2],
        instance_index: record[3],
        geometry: record[4],
        primitive: record[5],
        object_to_world: std::array::from_fn(|i| f32::from_bits(record[8 + i])),
    })
}

fn oracle(scene: &Scene, ray: &RayInput, callback: bool) -> Option<Hit> {
    let mut best: Option<Hit> = None;
    let mut best_t = f64::from(ray.tmax);
    for (i, inst) in scene.instances.iter().enumerate() {
        let Some(b) = inst.blas else { continue };
        if u32::from(inst.mask) & ray.cull_mask == 0 {
            continue;
        }
        let inv = invert_affine_3x4(&inst.transform);
        let o = transform_point(&inv, ray.origin);
        let d = transform_dir(&inv, ray.dir);
        for (g, geom) in scene.blases[b].geoms.iter().enumerate() {
            for (p, tri) in geom.tris.iter().enumerate() {
                let Some((t, ..)) = intersect_tri_f64(o, d, tri, f64::from(ray.tmin), best_t) else {
                    continue;
                };
                if callback && !geom.opaque && !callback_accepts(p as u32) {
                    continue;
                }
                best_t = t;
                best = Some(Hit {
                    t: t as f32,
                    instance_id: inst.id & 0x00ff_ffff,
                    instance_index: i as u32,
                    geometry: g as u32,
                    primitive: p as u32,
                    object_to_world: std::array::from_fn(|k| inst.transform[k / 4][k % 4]),
                });
            }
        }
    }
    best
}

/// A ray whose closest hit lies this close to another candidate's t is left out of the exact
/// comparison of which triangle won (f32 walks and the f64 oracle may order them either way).
const T_TOLERANCE: f32 = 1e-4;

fn near_tie(scene: &Scene, ray: &RayInput, callback: bool, best: Option<Hit>) -> bool {
    let Some(best) = best else { return false };
    for (i, inst) in scene.instances.iter().enumerate() {
        let Some(b) = inst.blas else { continue };
        if u32::from(inst.mask) & ray.cull_mask == 0 {
            continue;
        }
        let inv = invert_affine_3x4(&inst.transform);
        let o = transform_point(&inv, ray.origin);
        let d = transform_dir(&inv, ray.dir);
        for (g, geom) in scene.blases[b].geoms.iter().enumerate() {
            for (p, tri) in geom.tris.iter().enumerate() {
                if (i as u32, g as u32, p as u32) == (best.instance_index, best.geometry, best.primitive) {
                    continue;
                }
                let Some((t, ..)) = intersect_tri_f64(o, d, tri, f64::from(ray.tmin), f64::from(ray.tmax)) else {
                    continue;
                };
                if callback && !geom.opaque && !callback_accepts(p as u32) {
                    continue;
                }
                if (t - f64::from(best.t)).abs() <= f64::from(T_TOLERANCE) {
                    return true;
                }
            }
        }
    }
    false
}

fn same_hit(label: &str, lane: usize, got: Option<Hit>, want: Option<Hit>, tie: bool) -> Result<(), String> {
    match (got, want) {
        (None, None) => Ok(()),
        (Some(g), Some(w)) if tie => {
            if !near(g.t, w.t, T_TOLERANCE) {
                return Err(format!("{label} lane {lane}: t {} want {} (a near tie)", g.t, w.t));
            }
            Ok(())
        }
        (Some(g), Some(w)) => {
            let attrs = (g.instance_id, g.instance_index, g.geometry, g.primitive);
            let want_attrs = (w.instance_id, w.instance_index, w.geometry, w.primitive);
            if attrs != want_attrs {
                return Err(format!("{label} lane {lane}: (InstanceID, InstanceIndex, GeometryIndex, PrimitiveIndex) {attrs:?}, want {want_attrs:?}; got {g:?} want {w:?}"));
            }
            if !near(g.t, w.t, T_TOLERANCE) {
                return Err(format!("{label} lane {lane}: t {} want {}", g.t, w.t));
            }
            for k in 0..12 {
                if !near(g.object_to_world[k], w.object_to_world[k], 1e-6) {
                    return Err(format!("{label} lane {lane}: object-to-world[{k}] {} want {}", g.object_to_world[k], w.object_to_world[k]));
                }
            }
            Ok(())
        }
        (g, w) => Err(format!("{label} lane {lane}: hit {:?}, want {:?}", g.is_some(), w.is_some())),
    }
}

struct Compared {
    hits: usize,
    left_out: usize,
    errors: Vec<String>,
}

impl Compared {
    fn agree(&self, label: &str, lanes: usize) -> String {
        format!(
            "{label}: {lanes} lanes agree, {} hits, {} left out of the exact comparison (a second candidate within {T_TOLERANCE} of the hit)",
            self.hits, self.left_out
        )
    }
}

fn compare(label: &str, got: &[Option<Hit>], want: &[Option<Hit>], ties: Option<&[bool]>) -> Compared {
    assert_eq!(got.len(), want.len());
    let tie = |lane: usize| ties.is_some_and(|t| t[lane]);
    let errors: Vec<String> = got
        .iter()
        .zip(want)
        .enumerate()
        .filter_map(|(lane, (&g, &w))| same_hit(label, lane, g, w, tie(lane)).err())
        .collect();
    Compared {
        hits: want.iter().filter(|h| h.is_some()).count(),
        left_out: (0..want.len()).filter(|&lane| tie(lane)).count(),
        errors,
    }
}

fn assert_same(label: &str, got: &[Option<Hit>], want: &[Option<Hit>], ties: &[bool]) {
    let c = compare(label, got, want, Some(ties));
    if !c.errors.is_empty() {
        for e in c.errors.iter().take(12) {
            eprintln!("{e}");
        }
        panic!("{label}: {} of {} lanes differ ({} hits expected)", c.errors.len(), want.len(), c.hits);
    }
    eprintln!("{}", c.agree(label, want.len()));
}

struct Guest(Vec<(u64, Vec<u8>)>);

impl Guest {
    fn read(&self, page: u64, dst: &mut [u8]) -> bool {
        for (at, bytes) in &self.0 {
            if page >= *at && page + dst.len() as u64 <= *at + bytes.len() as u64 {
                let off = (page - at) as usize;
                dst.copy_from_slice(&bytes[off..off + dst.len()]);
                return true;
            }
        }
        false
    }
}

fn round_page(mut v: Vec<u8>) -> Vec<u8> {
    v.resize(v.len().max(1).next_multiple_of(PAGE), 0);
    v
}

fn console_memory(scene: &Scene, place: &Placement) -> Vec<(u64, Vec<u8>)> {
    let consoles: Vec<ConsoleBvh4> = scene.blases.iter().map(build_console_blas).collect();
    let mut mem = vec![(place.tlas, round_page(build_console_tlas(scene, &consoles, place)))];
    for (k, c) in consoles.into_iter().enumerate() {
        mem.push((place.blases[k], round_page(c.bytes)));
    }
    mem
}

fn run_cpu(code: &[u8], tlas: [u64; 2], walks: usize, structures: Vec<(u64, Vec<u8>)>, rays: &[RayInput]) -> Vec<Vec<Option<Hit>>> {
    let program = Program::new(code, true).expect("decode the console program");
    let mut mem = structures;
    mem.push((RAYS, round_page(pack_ray_bytes(rays))));
    mem.push((OUT, vec![0; (rays.len() as u64 * RECORD_BYTES) as usize].into_iter().collect::<Vec<u8>>()));
    let last = mem.len() - 1;
    mem[last].1 = round_page(std::mem::take(&mut mem[last].1));
    let guest = Guest(mem);
    let mut shadow = Shadow::new(|page, dst: &mut [u8]| guest.read(page, dst));
    let push = push_words(tlas, rays.len() as u32);
    let groups = [rays.len().div_ceil(LANES as usize) as u32, 1, 1];
    let ran = dispatch::Dispatch::new(&program, &IO, &push).run(groups, &mut shadow, 1 << 22);
    assert!(ran.stuck.is_none(), "interpreter stopped: {:?}", ran.stuck);
    assert!(!ran.late, "interpreter ran out of steps");
    let word = |addr: u64| -> u32 {
        let page = addr & !(PAGE as u64 - 1);
        let off = (addr - page) as usize;
        let w = shadow.written.get(&page).expect("output page written");
        u32::from_le_bytes(w.bytes[off..off + 4].try_into().unwrap())
    };
    (0..walks)
        .map(|w| {
            (0..rays.len())
                .map(|lane| {
                    let rec: Vec<u32> = (0..WALK_DWORDS)
                        .map(|d| word(OUT + lane as u64 * RECORD_BYTES + u64::from(w as u32 * WALK_DWORDS + d) * 4))
                        .collect();
                    decode(&rec)
                })
                .collect()
        })
        .collect()
}

fn random_tris(seed: u64, count: usize, z: (f32, f32)) -> Vec<[[f32; 3]; 3]> {
    let mut rng = Rng::new(seed);
    (0..count)
        .map(|_| {
            let (cx, cy, cz) = (rng.range(-4.0, 4.0), rng.range(-4.0, 4.0), rng.range(z.0, z.1));
            let s = rng.range(0.6, 1.8);
            [
                [cx, cy, cz],
                [cx + s, cy + rng.range(-0.3, 0.3), cz + rng.range(-0.3, 0.3)],
                [cx + rng.range(-0.3, 0.3), cy + s, cz + rng.range(-0.3, 0.3)],
            ]
        })
        .collect()
}

fn opaque(tris: Vec<[[f32; 3]; 3]>) -> BlasGeomSpec {
    BlasGeomSpec { tris, opaque: true }
}

fn rot_z(deg: f32, s: f32, t: [f32; 3]) -> [[f32; 4]; 3] {
    let (sn, cs) = deg.to_radians().sin_cos();
    [[cs * s, -sn * s, 0.0, t[0]], [sn * s, cs * s, 0.0, t[1]], [0.0, 0.0, s, t[2]]]
}

fn scene_one() -> Scene {
    Scene {
        blases: vec![BlasSpec { geoms: vec![opaque(random_tris(0x5ea1, 96, (4.0, 20.0)))] }],
        instances: vec![Instance { blas: Some(0), transform: identity_3x4(0.0, 0.0, 0.0), id: 0x00_0123, mask: 0xff }],
    }
}

fn scene_many() -> Scene {
    let b0 = BlasSpec {
        geoms: vec![
            opaque(quad_tris(-1.5, -1.5, 1.5, 1.5, 0.0, true).to_vec()),
            opaque(random_tris(0x5ea2, 12, (-0.5, 0.5))),
        ],
    };
    let b1 = BlasSpec { geoms: vec![opaque(random_tris(0x5ea3, 24, (-1.0, 1.0)))] };
    Scene {
        blases: vec![b0, b1],
        instances: vec![
            Instance { blas: Some(0), transform: identity_3x4(-3.0, -2.0, 8.0), id: 0x10_0001, mask: 0x01 },
            Instance { blas: Some(1), transform: rot_z(30.0, 0.8, [2.5, 1.0, 10.0]), id: 0x20_0002, mask: 0x02 },
            Instance { blas: Some(0), transform: identity_3x4(0.0, 0.0, 5.0), id: 0x30_0003, mask: 0x00 },
            Instance {
                blas: Some(0),
                transform: [[-1.0, 0.0, 0.0, 2.0], [0.0, 1.0, 0.0, -2.5], [0.0, 0.0, 1.0, 12.0]],
                id: 0x40_0004,
                mask: 0x04,
            },
            Instance { blas: Some(1), transform: rot_z(-75.0, 1.3, [-1.0, 3.0, 14.0]), id: 0x50_0005, mask: 0x01 },
        ],
    }
}

fn scene_non_opaque() -> Scene {
    let mut layers = Vec::new();
    for k in 0..6 {
        let z = k as f32 * 0.7;
        let off = k as f32 * 0.13;
        layers.extend(quad_tris(-2.0 + off, -2.0, 2.0 + off, 2.0 - off, z, k % 2 == 0));
    }
    let blas = BlasSpec {
        geoms: vec![
            BlasGeomSpec { tris: layers, opaque: false },
            opaque(quad_tris(-3.0, -3.0, 3.0, 3.0, 5.0, true).to_vec()),
        ],
    };
    Scene {
        blases: vec![blas],
        instances: vec![
            Instance { blas: Some(0), transform: identity_3x4(-2.0, 0.0, 6.0), id: 0x11, mask: 0xff },
            Instance { blas: Some(0), transform: rot_z(20.0, 1.0, [2.0, 0.5, 7.0]), id: 0x22, mask: 0xff },
            Instance { blas: Some(0), transform: identity_3x4(0.0, -3.5, 9.0), id: 0x33, mask: 0xff },
        ],
    }
}

fn scene_unbuilt() -> Scene {
    let mut s = scene_many();
    for inst in &mut s.instances {
        inst.mask = 0xff;
    }
    s.instances.insert(1, Instance { blas: None, transform: identity_3x4(0.0, 0.0, 2.0), id: 0x66_0066, mask: 0xff });
    s
}

fn rays_toward(seed: u64, count: usize, cull_masks: &[u32]) -> Vec<RayInput> {
    let mut rng = Rng::new(seed);
    (0..count)
        .map(|i| {
            let origin = [rng.range(-3.0, 3.0), rng.range(-3.0, 3.0), rng.range(-2.0, 0.0)];
            let target = [rng.range(-5.0, 5.0), rng.range(-5.0, 5.0), rng.range(6.0, 16.0)];
            let dir = normalize3(sub3(target, origin));
            RayInput::new(origin, dir, 0.0, 64.0, cull_masks[i % cull_masks.len()], 0)
        })
        .collect()
}

const RAY_COUNT: usize = 512;

struct Case {
    label: &'static str,
    region: u64,
    walks: Vec<Walk>,
    scenes: Vec<Option<Scene>>,
    rays: Vec<RayInput>,
}

impl Case {
    fn places(&self) -> Vec<Option<Placement>> {
        self.scenes
            .iter()
            .enumerate()
            .map(|(k, s)| s.as_ref().map(|s| Placement::new(self.region, k as u64, s.blases.len())))
            .collect()
    }

    fn tlas_addresses(&self) -> [u64; 2] {
        let p = self.places();
        let at = |k: usize| p.get(k).and_then(|p| p.as_ref()).map_or(0, |p| p.tlas);
        [at(0), at(1)]
    }

    fn code(&self) -> Vec<u8> {
        assemble_program(&self.walks)
    }

    fn expected(&self) -> Vec<Vec<Option<Hit>>> {
        self.scenes
            .iter()
            .zip(&self.walks)
            .map(|(s, w)| {
                self.rays
                    .iter()
                    .map(|r| s.as_ref().and_then(|s| oracle(s, r, w.callback)))
                    .collect()
            })
            .collect()
    }

    fn ties(&self) -> Vec<Vec<bool>> {
        self.scenes
            .iter()
            .zip(&self.walks)
            .map(|(s, w)| {
                self.rays
                    .iter()
                    .map(|r| s.as_ref().is_some_and(|s| near_tie(s, r, w.callback, oracle(s, r, w.callback))))
                    .collect()
            })
            .collect()
    }

    fn cpu(&self) -> Vec<Option<Vec<Option<Hit>>>> {
        let places = self.places();
        let mut mem = Vec::new();
        for (s, p) in self.scenes.iter().zip(&places) {
            if let (Some(s), Some(p)) = (s, p) {
                mem.extend(console_memory(s, p));
            }
        }
        if self.scenes.iter().any(Option::is_none) {
            return self.scenes.iter().map(|_| None).collect();
        }
        run_cpu(&self.code(), self.tlas_addresses(), self.walks.len(), mem, &self.rays).into_iter().map(Some).collect()
    }
}

fn case_one() -> Case {
    Case { label: "case 1 (one BLAS, one instance)", region: 0, walks: vec![Walk { tlas: 4, callback: false }], scenes: vec![Some(scene_one())], rays: rays_toward(0xc1, RAY_COUNT, &[0xff]) }
}

fn case_many() -> Case {
    Case {
        label: "case 2 (instances, transforms, masks)", region: 1,
        walks: vec![Walk { tlas: 4, callback: false }],
        scenes: vec![Some(scene_many())],
        rays: rays_toward(0xc2, RAY_COUNT, &[0xff, 0x01, 0x02, 0x04, 0x05]),
    }
}

fn case_callback() -> Case {
    Case { label: "case 3 (non-opaque, candidate callback)", region: 2, walks: vec![Walk { tlas: 4, callback: true }], scenes: vec![Some(scene_non_opaque())], rays: rays_toward(0xc3, RAY_COUNT, &[0xff]) }
}

fn case_two() -> Case {
    Case {
        label: "case 4 (two walks, two TLASes)", region: 3,
        walks: vec![Walk { tlas: 4, callback: false }, Walk { tlas: 6, callback: false }],
        scenes: vec![Some(scene_one()), Some(scene_many())],
        rays: rays_toward(0xc4, RAY_COUNT, &[0xff, 0x01, 0x06]),
    }
}

fn case_null() -> Case {
    Case { label: "case 5 (TLAS address 0)", region: 4, walks: vec![Walk { tlas: 4, callback: false }], scenes: vec![None], rays: rays_toward(0xc5, RAY_COUNT, &[0xff]) }
}

fn case_unbuilt() -> Case {
    Case { label: "case 6 (instance over an unbuilt BLAS)", region: 5, walks: vec![Walk { tlas: 4, callback: false }], scenes: vec![Some(scene_unbuilt())], rays: rays_toward(0xc6, RAY_COUNT, &[0xff]) }
}

fn all_cases() -> Vec<Case> {
    vec![case_one(), case_many(), case_callback(), case_two(), case_null(), case_unbuilt()]
}

const OP_CONVERT_U_TO_AS: u32 = 4447;
const OP_RAY_QUERY_INITIALIZE: u32 = 4473;

fn count_op(words: &[u32], op: u32) -> usize {
    let mut at = 5;
    let mut n = 0;
    while at < words.len() {
        let len = (words[at] >> 16) as usize;
        n += usize::from(words[at] & 0xffff == op);
        at += len.max(1);
    }
    n
}

#[test]
fn offline_every_case_program_lifts_under_structures() {
    for case in all_cases() {
        let compiled = translate_gfx10_to_spirv(&case.code(), &shader_options(structures_target()))
            .unwrap_or_else(|e| panic!("{}: the lifter refuses the program: {e}", case.label));
        assert!(!compiled.uses_bvh64, "{}: a walk was left on the console nodes", case.label);
        let walks = case.walks.len();
        assert_eq!(count_op(&compiled.words, OP_RAY_QUERY_INITIALIZE), walks, "{}: one ray query per walk", case.label);
        assert_eq!(count_op(&compiled.words, OP_CONVERT_U_TO_AS), walks, "{}: one TLAS bound per walk", case.label);
    }
}

#[test]
fn offline_interpreter_walk_matches_exact_oracle() {
    for case in all_cases() {
        let want = case.expected();
        let ties = case.ties();
        for (w, got) in case.cpu().into_iter().enumerate() {
            let Some(got) = got else { continue };
            let hits = want[w].iter().filter(|h| h.is_some()).count();
            assert!(hits >= RAY_COUNT / 8, "{} walk {w}: only {hits} hits, the scene misses its rays", case.label);
            assert_same(&format!("{} walk {w}: interpreter vs oracle", case.label), &got, &want[w], &ties[w]);
        }
    }

    let many = case_many();
    let want = &many.expected()[0];
    assert!(want.iter().flatten().any(|h| h.instance_index > 2), "case 2: no hit past the masked-out instance");
    let unmasked: Vec<_> = many.rays.iter().map(|r| oracle(&scene_many_unmasked(), r, false)).collect();
    assert!(unmasked.iter().flatten().any(|h| h.instance_index == 2), "case 2: the masked-out instance would be hit");

    let cb = case_callback();
    let with: Vec<_> = cb.rays.iter().map(|r| oracle(&cb.scenes[0].clone().unwrap(), r, true)).collect();
    let without: Vec<_> = cb.rays.iter().map(|r| oracle(&cb.scenes[0].clone().unwrap(), r, false)).collect();
    let changed = with.iter().zip(&without).filter(|(a, b)| a != b).count();
    assert!(changed >= 32, "case 3: the callback changes only {changed} answers");
    assert!(with.iter().flatten().any(|h| h.geometry == 0), "case 3: no non-opaque commit");

    let unbuilt = case_unbuilt();
    let mut front = unbuilt.scenes[0].clone().unwrap();
    front.instances[1].blas = Some(0);
    let would: Vec<_> = unbuilt.rays.iter().map(|r| oracle(&front, r, false)).collect();
    let behind = would.iter().flatten().filter(|h| h.instance_index == 1).count();
    assert!(behind >= 32, "case 6: only {behind} rays reach the unbuilt instance");
}

fn scene_many_unmasked() -> Scene {
    let mut s = scene_many();
    s.instances[2].mask = 0xff;
    s
}
