#![allow(dead_code)]

use pengvin_gpu::host_rt::console_blas::{
    HEADER_FLAG_IS_BLAS, HEADER_SIZE, HEADER_VERSION, LEAF_FLAG_OPAQUE, NODE_PTR_INVALID, NODE_UNIT,
};
use pengvin_shader::harness::asm::{Arg, END, Mods, assemble};

pub const MISS: u32 = u32::MAX;

pub const TITLE_BVH_DESC: [u32; 4] = [0, 0x8000_0000, 0xffff_ffff, 0x8900_03ff];

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn unit(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }

    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }
}

pub fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = dot3(v, v).sqrt().max(1e-20);
    [v[0] / len, v[1] / len, v[2] / len]
}

pub fn near(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol
}

pub fn quad_tris(x0: f32, y0: f32, x1: f32, y1: f32, z: f32, ccw_from_neg_z: bool) -> [[[f32; 3]; 3]; 2] {
    let v0 = [x0, y0, z];
    let v1 = [x1, y0, z];
    let v2 = [x1, y1, z];
    let v3 = [x0, y1, z];
    if ccw_from_neg_z {
        [[v0, v1, v2], [v0, v2, v3]]
    } else {
        [[v0, v2, v1], [v0, v3, v2]]
    }
}

pub fn identity_3x4(tx: f32, ty: f32, tz: f32) -> [[f32; 4]; 3] {
    [[1.0, 0.0, 0.0, tx], [0.0, 1.0, 0.0, ty], [0.0, 0.0, 1.0, tz]]
}

pub fn det3x3_f64(m: &[[f32; 4]; 3]) -> f64 {
    let a = |r: usize, c: usize| f64::from(m[r][c]);
    a(0, 0) * (a(1, 1) * a(2, 2) - a(1, 2) * a(2, 1))
        - a(0, 1) * (a(1, 0) * a(2, 2) - a(1, 2) * a(2, 0))
        + a(0, 2) * (a(1, 0) * a(2, 1) - a(1, 1) * a(2, 0))
}

pub fn invert_affine_3x4(m: &[[f32; 4]; 3]) -> [[f64; 4]; 3] {
    let a = |r: usize, c: usize| f64::from(m[r][c]);
    let det = det3x3_f64(m);
    assert!(det.abs() > 1e-12, "singular 3x4 transform");
    let inv_det = 1.0 / det;
    let r = [
        [
            (a(1, 1) * a(2, 2) - a(1, 2) * a(2, 1)) * inv_det,
            (a(0, 2) * a(2, 1) - a(0, 1) * a(2, 2)) * inv_det,
            (a(0, 1) * a(1, 2) - a(0, 2) * a(1, 1)) * inv_det,
        ],
        [
            (a(1, 2) * a(2, 0) - a(1, 0) * a(2, 2)) * inv_det,
            (a(0, 0) * a(2, 2) - a(0, 2) * a(2, 0)) * inv_det,
            (a(0, 2) * a(1, 0) - a(0, 0) * a(1, 2)) * inv_det,
        ],
        [
            (a(1, 0) * a(2, 1) - a(1, 1) * a(2, 0)) * inv_det,
            (a(0, 1) * a(2, 0) - a(0, 0) * a(2, 1)) * inv_det,
            (a(0, 0) * a(1, 1) - a(0, 1) * a(1, 0)) * inv_det,
        ],
    ];
    let t = [a(0, 3), a(1, 3), a(2, 3)];
    let mut out = [[0.0f64; 4]; 3];
    for i in 0..3 {
        out[i][0] = r[i][0];
        out[i][1] = r[i][1];
        out[i][2] = r[i][2];
        out[i][3] = -(r[i][0] * t[0] + r[i][1] * t[1] + r[i][2] * t[2]);
    }
    out
}

pub fn transform_point(m: &[[f64; 4]; 3], p: [f32; 3]) -> [f64; 3] {
    let [x, y, z] = [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])];
    [
        m[0][0] * x + m[0][1] * y + m[0][2] * z + m[0][3],
        m[1][0] * x + m[1][1] * y + m[1][2] * z + m[1][3],
        m[2][0] * x + m[2][1] * y + m[2][2] * z + m[2][3],
    ]
}

pub fn transform_dir(m: &[[f64; 4]; 3], d: [f32; 3]) -> [f64; 3] {
    let [x, y, z] = [f64::from(d[0]), f64::from(d[1]), f64::from(d[2])];
    [
        m[0][0] * x + m[0][1] * y + m[0][2] * z,
        m[1][0] * x + m[1][1] * y + m[1][2] * z,
        m[2][0] * x + m[2][1] * y + m[2][2] * z,
    ]
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct RayInput {
    pub origin: [f32; 3],
    pub tmax: f32,
    pub dir: [f32; 3],
    pub tmin: f32,
    pub inv_dir: [f32; 3],
    pub active: u32,
    pub cull_mask: u32,
    pub ray_flags: u32,
    pub pad0: u32,
    pub pad1: u32,
}

impl RayInput {
    pub fn new(origin: [f32; 3], dir: [f32; 3], tmin: f32, tmax: f32, cull_mask: u32, ray_flags: u32) -> Self {
        Self {
            origin,
            tmax,
            dir,
            tmin,
            inv_dir: [1.0 / dir[0], 1.0 / dir[1], 1.0 / dir[2]],
            active: 1,
            cull_mask,
            ray_flags,
            pad0: 0,
            pad1: 0,
        }
    }

    pub fn is_vulkan_valid(&self) -> bool {
        if self.active == 0 {
            return false;
        }
        let finite = self.origin.iter().all(|v| v.is_finite())
            && self.dir.iter().all(|v| v.is_finite())
            && self.tmin.is_finite()
            && self.tmax.is_finite();
        let len_sq = dot3(self.dir, self.dir);
        finite && len_sq > 0.0 && self.tmin >= 0.0 && self.tmax > self.tmin
    }
}

#[derive(Clone)]
pub struct BlasGeomSpec {
    pub tris: Vec<[[f32; 3]; 3]>,
    pub opaque: bool,
}

#[derive(Clone)]
pub struct BlasSpec {
    pub geoms: Vec<BlasGeomSpec>,
}

pub struct ConsoleBvh4 {
    pub bytes: Vec<u8>,
    pub root_ptr: u32,
    pub leaf_count: usize,
}

pub fn tri_bounds(tri: &[[f32; 3]; 3]) -> ([f32; 3], [f32; 3]) {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for v in tri {
        for c in 0..3 {
            lo[c] = lo[c].min(v[c]);
            hi[c] = hi[c].max(v[c]);
        }
    }
    (lo, hi)
}

pub fn tri_centroid(tri: &[[f32; 3]; 3]) -> [f32; 3] {
    [
        (tri[0][0] + tri[1][0] + tri[2][0]) / 3.0,
        (tri[0][1] + tri[1][1] + tri[2][1]) / 3.0,
        (tri[0][2] + tri[1][2] + tri[2][2]) / 3.0,
    ]
}

pub fn union_bounds(a: ([f32; 3], [f32; 3]), b: ([f32; 3], [f32; 3])) -> ([f32; 3], [f32; 3]) {
    (
        [a.0[0].min(b.0[0]), a.0[1].min(b.0[1]), a.0[2].min(b.0[2])],
        [a.1[0].max(b.1[0]), a.1[1].max(b.1[1]), a.1[2].max(b.1[2])],
    )
}

pub fn build_console_blas(blas: &BlasSpec) -> ConsoleBvh4 {
    struct LeafItem {
        ptr: u32,
        bounds: ([f32; 3], [f32; 3]),
        centroid: [f32; 3],
    }

    let mut bytes = vec![0u8; HEADER_SIZE];
    let mut items = Vec::new();
    for (g_idx, geom) in blas.geoms.iter().enumerate() {
        for (p_idx, &tri) in geom.tris.iter().enumerate() {
            let at = bytes.len();
            bytes.resize(at + NODE_UNIT, 0);
            // +0x00..+0x23: v0, v1, v2
            for (vi, v) in tri.iter().enumerate() {
                for (ci, &val) in v.iter().enumerate() {
                    let off = at + vi * 12 + ci * 4;
                    bytes[off..off + 4].copy_from_slice(&val.to_le_bytes());
                }
            }
            // +0x30: geometry_index << 8 | flags
            let g_word = ((g_idx as u32) << 8) | (u32::from(geom.opaque) * LEAF_FLAG_OPAQUE);
            bytes[at + 0x30..at + 0x34].copy_from_slice(&g_word.to_le_bytes());
            // +0x34: prim0, +0x38: prim1 (unused -> PRIMITIVE_DROPPED)
            bytes[at + 0x34..at + 0x38].copy_from_slice(&(p_idx as u32).to_le_bytes());
            bytes[at + 0x38..at + 0x3c].copy_from_slice(&u32::MAX.to_le_bytes());
            // +0x3c: TRIANGLE_ID (kind 0, barycentric weights (v1, v2) = 1 | (2 << 2) = 0x09 matching Vulkan (u, v))
            let tri_id: u32 = 0x09;
            bytes[at + 0x3c..at + 0x40].copy_from_slice(&tri_id.to_le_bytes());

            let node_index = (at / NODE_UNIT) as u32;
            items.push(LeafItem {
                ptr: node_index << 3,
                bounds: tri_bounds(&tri),
                centroid: tri_centroid(&tri),
            });
        }
    }

    let leaf_count = items.len();
    fn build_node(bytes: &mut Vec<u8>, items: &mut [LeafItem]) -> (u32, ([f32; 3], [f32; 3])) {
        if items.len() == 1 {
            return (items[0].ptr, items[0].bounds);
        }
        let mut c_lo = [f32::INFINITY; 3];
        let mut c_hi = [f32::NEG_INFINITY; 3];
        for it in items.iter() {
            for c in 0..3 {
                c_lo[c] = c_lo[c].min(it.centroid[c]);
                c_hi[c] = c_hi[c].max(it.centroid[c]);
            }
        }
        let extent = [c_hi[0] - c_lo[0], c_hi[1] - c_lo[1], c_hi[2] - c_lo[2]];
        let axis = if extent[0] >= extent[1] && extent[0] >= extent[2] {
            0
        } else if extent[1] >= extent[2] {
            1
        } else {
            2
        };
        items.sort_by(|a, b| a.centroid[axis].total_cmp(&b.centroid[axis]));

        let n = items.len();
        let mut chunks: Vec<&mut [LeafItem]> = Vec::new();
        if n <= 4 {
            let mut rest = items;
            while !rest.is_empty() {
                let (h, t) = rest.split_at_mut(1);
                chunks.push(h);
                rest = t;
            }
        } else {
            let q = n / 4;
            let rem = n % 4;
            let mut rest = items;
            for i in 0..4 {
                let take = q + usize::from(i < rem);
                let (h, t) = rest.split_at_mut(take);
                chunks.push(h);
                rest = t;
            }
        }

        let mut child_ptrs = [MISS; 4];
        let mut child_bounds = [([0.0f32; 3], [0.0f32; 3]); 4];
        let mut total = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        for (i, ch) in chunks.into_iter().enumerate() {
            let (p, b) = build_node(bytes, ch);
            child_ptrs[i] = p;
            child_bounds[i] = b;
            total = union_bounds(total, b);
        }

        let at = bytes.len();
        bytes.resize(at + 128, 0);
        for i in 0..4 {
            bytes[at + i * 4..at + i * 4 + 4].copy_from_slice(&child_ptrs[i].to_le_bytes());
            if child_ptrs[i] != MISS {
                let (lo, hi) = child_bounds[i];
                for c in 0..3 {
                    let off_lo = at + 16 + i * 24 + c * 4;
                    let off_hi = at + 16 + i * 24 + 12 + c * 4;
                    bytes[off_lo..off_lo + 4].copy_from_slice(&lo[c].to_le_bytes());
                    bytes[off_hi..off_hi + 4].copy_from_slice(&hi[c].to_le_bytes());
                }
            }
        }
        let ptr = (((at / NODE_UNIT) as u32) << 3) | 5;
        (ptr, total)
    }

    let root_ptr = if items.is_empty() {
        NODE_PTR_INVALID
    } else {
        let (rp, _) = build_node(&mut bytes, &mut items);
        rp
    };

    let flags_and_ver = HEADER_FLAG_IS_BLAS | HEADER_VERSION;
    let total_bytes = bytes.len() as u32;
    bytes[0x00..0x04].copy_from_slice(&flags_and_ver.to_le_bytes());
    bytes[0x08..0x0c].copy_from_slice(&total_bytes.to_le_bytes());
    bytes[0x30..0x34].copy_from_slice(&root_ptr.to_le_bytes());
    // +0x3c: quantization word = 0 (unquantized float32)

    ConsoleBvh4 {
        bytes,
        root_ptr,
        leaf_count,
    }
}

pub struct Asm {
    pub code: Vec<u8>,
    pub labels: Vec<Option<usize>>,
    pub fixups: Vec<(usize, u32, usize)>,
}

pub const EXEC: u8 = 126;
pub const VCC: u8 = 106;
pub const S_BRANCH: u32 = 0xbf82_0000;
pub const S_CBRANCH_EXECZ: u32 = 0xbf88_0000;

impl Asm {
    pub fn new() -> Self {
        Self {
            code: Vec::new(),
            labels: Vec::new(),
            fixups: Vec::new(),
        }
    }

    pub fn label(&mut self) -> usize {
        let id = self.labels.len();
        self.labels.push(None);
        id
    }

    pub fn bind(&mut self, id: usize) {
        self.labels[id] = Some(self.code.len());
    }

    pub fn op(&mut self, name: &str, dst: Option<Arg>, src: &[Arg]) {
        let words = assemble(name, dst, src, Mods::default())
            .unwrap_or_else(|| panic!("assemble {name} failed"));
        self.raw(&words);
    }

    pub fn raw(&mut self, words: &[u32]) {
        for &w in words {
            self.code.extend_from_slice(&w.to_le_bytes());
        }
    }

    pub fn branch(&mut self, base: u32, target: usize) {
        let pos = self.code.len();
        self.fixups.push((pos, base, target));
        self.raw(&[base]);
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.raw(&[END]);
        for (pos, base, target) in self.fixups {
            let dest = self.labels[target].expect("unbound label");
            let rel = (dest as isize - (pos as isize + 4)) / 4;
            let word = base | ((rel as i16) as u16 as u32);
            self.code[pos..pos + 4].copy_from_slice(&word.to_le_bytes());
        }
        self.code
    }
}

pub fn pack_ray_bytes(rays: &[RayInput]) -> Vec<u8> {
    let mut out = Vec::with_capacity(size_of_val(rays));
    for r in rays {
        let bytes = unsafe {
            std::slice::from_raw_parts((r as *const RayInput).cast::<u8>(), size_of::<RayInput>())
        };
        out.extend_from_slice(bytes);
    }
    out
}

pub fn intersect_tri_f64(
    orig: [f64; 3],
    dir: [f64; 3],
    tri: &[[f32; 3]; 3],
    tmin: f64,
    tmax: f64,
) -> Option<(f64, f64, f64, bool)> {
    let v0 = tri[0].map(f64::from);
    let v1 = tri[1].map(f64::from);
    let v2 = tri[2].map(f64::from);
    let e1 = [v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]];
    let e2 = [v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]];
    let pvec = [
        dir[1] * e2[2] - dir[2] * e2[1],
        dir[2] * e2[0] - dir[0] * e2[2],
        dir[0] * e2[1] - dir[1] * e2[0],
    ];
    let det = e1[0] * pvec[0] + e1[1] * pvec[1] + e1[2] * pvec[2];
    if det.abs() < 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    let tvec = [orig[0] - v0[0], orig[1] - v0[1], orig[2] - v0[2]];
    let u = (tvec[0] * pvec[0] + tvec[1] * pvec[1] + tvec[2] * pvec[2]) * inv_det;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let qvec = [
        tvec[1] * e1[2] - tvec[2] * e1[1],
        tvec[2] * e1[0] - tvec[0] * e1[2],
        tvec[0] * e1[1] - tvec[1] * e1[0],
    ];
    let v = (dir[0] * qvec[0] + dir[1] * qvec[1] + dir[2] * qvec[2]) * inv_det;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = (e2[0] * qvec[0] + e2[1] * qvec[1] + e2[2] * qvec[2]) * inv_det;
    if t < tmin || t > tmax {
        return None;
    }
    // Vulkan front-face convention: CCW viewed from ray origin => dot(dir, e1 x e2) < 0 => det > 0.
    let front_obj = det > 0.0;
    Some((t, u, v, front_obj))
}
