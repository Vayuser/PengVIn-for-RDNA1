mod common;

use common::*;

use pengvin_gpu::host_rt::console_blas::extract_triangles;
use pengvin_shader::gfx10::exec::Program;
use pengvin_shader::harness::asm::Arg;
use pengvin_shader::harness::dispatch::{self, PAGE, Shadow};
use pengvin_shader::native::ComputeIo;

const MATERIAL_STRIDE_DWORDS: u32 = 0x74 / 4; // 29 dwords = 116 bytes
const MAT_FLAG_OPAQUE: u32 = 1 << 0;
const MAT_FLAG_FRONT_ONLY: u32 = 1 << 1;

const VK_GEOMETRY_INSTANCE_TRIANGLE_FLIP_FACING_BIT_KHR: u32 = 0x0000_0002;
const VK_GEOMETRY_INSTANCE_FORCE_NO_OPAQUE_BIT_KHR: u32 = 0x0000_0008;

const RAY_FLAG_OPAQUE: u32 = 0x01;
const RAY_FLAG_NO_OPAQUE: u32 = 0x02;
const RAY_FLAG_CULL_BACK_FACING: u32 = 0x10;

const WALK_NODES: u64 = 0x10_1000_0000;
const WALK_RAYS: u64 = 0x10_1100_0000;
const WALK_OUT: u64 = 0x10_1200_0000;
const WALK_IO: ComputeIo = ComputeIo {
    rsrc2: (14 << 1) | (1 << 7) | (32 << 15), // 14 user SGPRs + tgid_x in s14 + 16 KiB LDS
    threads: [64, 1, 1],
};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct HitOut {
    prim_id: u32,
    t_bits: u32,
    u_bits: u32,
    v_bits: u32,
    geom_idx: u32,
    custom_idx: u32,
    sbt_offset: u32,
    flags: u32, // bit 0 = hit, bit 1 = front_face, bits 8..15 = instance_id
}

impl HitOut {
    fn miss(tmax: f32) -> Self {
        Self {
            prim_id: MISS,
            t_bits: tmax.to_bits(),
            u_bits: 0,
            v_bits: 0,
            geom_idx: MISS,
            custom_idx: MISS,
            sbt_offset: MISS,
            flags: 0,
        }
    }

    fn is_hit(&self) -> bool {
        (self.flags & 1) != 0 && self.prim_id != MISS
    }

    fn t(&self) -> f32 {
        f32::from_bits(self.t_bits)
    }
}

#[derive(Clone)]
struct InstanceSpec {
    blas_index: usize,
    transform: [[f32; 4]; 3],
    custom_index: u32, // 24-bit
    mask: u8,
    sbt_offset: u32, // 24-bit
    flags: u8,       // VK_GEOMETRY_INSTANCE_* bits
}

#[derive(Clone)]
struct SceneSpec {
    blases: Vec<BlasSpec>,
    instances: Vec<InstanceSpec>,
    materials: Vec<u32>,
}

impl SceneSpec {
    fn build_material_buffer(flags_per_mat: &[u32]) -> Vec<u32> {
        let count = flags_per_mat.len().max(1);
        let mut buf = vec![0u32; count * MATERIAL_STRIDE_DWORDS as usize];
        for (i, &f) in flags_per_mat.iter().enumerate() {
            buf[i * MATERIAL_STRIDE_DWORDS as usize] = f;
        }
        buf
    }

    fn material_flags(&self, sbt_offset: u32, geom_idx: u32) -> u32 {
        let idx = sbt_offset.saturating_add(geom_idx) as usize;
        let word_idx = idx * MATERIAL_STRIDE_DWORDS as usize;
        self.materials.get(word_idx).copied().unwrap_or(MAT_FLAG_OPAQUE)
    }
}

/// Push SGPR layout:
///   s[0:1]  = WALK_RAYS (64-byte RayInput records)
///   s[2:3]  = WALK_OUT  (16-byte `[prim_id, t_bits, u_bits, v_bits]` outputs)
///   s4      = root_ptr
///   s5      = WALK_NODES >> 35 (high bits for 64-bit node pointer)
///   s6      = ray_count
///   s7      = 0
///   s[8:11] = BVH descriptor (`TITLE_BVH_DESC` with base = `WALK_NODES >> 8`)
///   s[12:13] = WALK_NODES base address (for reading leaf `PrimitiveIndex` at `+0x34`)
fn assemble_console_bvh64_walk() -> Vec<u8> {
    let mut a = Asm::new();
    let l_exit = a.label();
    let l_loop = a.label();
    let l_done = a.label();
    let l_not_box = a.label();
    let l_skip3 = a.label();
    let l_skip2 = a.label();
    let l_skip1 = a.label();
    let l_not_tri = a.label();
    let l_skip_hit = a.label();
    let l_no_pop = a.label();

    // v25 = lane << 2; v2 = global_id = (s14 << 6) + v0
    a.op("v_lshlrev_b32", Some(Arg::V(25)), &[Arg::Code(128 + 2), Arg::V(0)]);
    a.op("v_lshl_add_u32", Some(Arg::V(2)), &[Arg::S(14), Arg::Code(128 + 6), Arg::V(0)]);
    a.op("v_cmp_lt_u32", None, &[Arg::V(2), Arg::S(6)]);
    a.op("s_and_b64", Some(Arg::S(EXEC)), &[Arg::S(EXEC), Arg::S(VCC)]);
    a.branch(S_CBRANCH_EXECZ, l_exit);
    a.op("s_mov_b64", Some(Arg::S(16)), &[Arg::S(EXEC)]);

    a.op("v_lshlrev_b32", Some(Arg::V(1)), &[Arg::Code(128 + 6), Arg::V(2)]);
    a.raw(&[0xdc38_8000, (16 << 24) | 1]); // v16..19 = [ox, oy, oz, tmax]
    a.op("v_mov_b32", Some(Arg::V(7)), &[Arg::V(16)]);
    a.op("v_mov_b32", Some(Arg::V(8)), &[Arg::V(17)]);
    a.op("v_mov_b32", Some(Arg::V(9)), &[Arg::V(18)]);
    a.op("v_mov_b32", Some(Arg::V(6)), &[Arg::V(19)]);
    a.raw(&[0xdc38_8000 | 16, (10 << 24) | 1]); // v10..13 = [dx, dy, dz, tmin]
    a.op("v_mov_b32", Some(Arg::V(3)), &[Arg::V(13)]);
    a.raw(&[0xdc38_8000 | 32, (13 << 24) | 1]); // v13..16 = [ix, iy, iz, active]

    a.op("v_mov_b32", Some(Arg::V(26)), &[Arg::Lit(MISS)]);
    a.op("v_mov_b32", Some(Arg::V(30)), &[Arg::Lit(256)]);

    a.op("v_mov_b32", Some(Arg::V(20)), &[Arg::V(26)]);
    a.op("v_mov_b32", Some(Arg::V(21)), &[Arg::V(6)]);
    a.op("v_mov_b32", Some(Arg::V(22)), &[Arg::Code(128)]);
    a.op("v_mov_b32", Some(Arg::V(23)), &[Arg::Code(128)]);

    a.raw(&[0xd834_0000, (26 << 8) | 25]); // ds_write_b32 v25, v26
    a.op("v_add_nc_u32", Some(Arg::V(24)), &[Arg::V(25), Arg::V(30)]);

    a.op("v_mov_b32", Some(Arg::V(4)), &[Arg::S(4)]);
    a.op("v_mov_b32", Some(Arg::V(5)), &[Arg::S(5)]);

    a.bind(l_loop);
    a.op("v_cmp_ne_u32", None, &[Arg::V(4), Arg::V(26)]);
    a.op("s_and_b64", Some(Arg::S(EXEC)), &[Arg::S(EXEC), Arg::S(VCC)]);
    a.branch(S_CBRANCH_EXECZ, l_done);

    // image_bvh64_intersect_ray v[16:19], v[4:15], s[8:11]
    a.raw(&[0xf19c_8f01, (2 << 16) | (16 << 8) | 4]);

    a.op("v_and_b32", Some(Arg::V(27)), &[Arg::Code(128 + 6), Arg::V(4)]);
    a.op("v_cmp_eq_u32", Some(Arg::S(18)), &[Arg::Code(128 + 4), Arg::V(27)]);

    a.op("s_and_saveexec_b64", Some(Arg::S(20)), &[Arg::S(18)]);
    a.branch(S_CBRANCH_EXECZ, l_not_box);
    for (child_reg, skip_lbl) in [(19u8, l_skip3), (18u8, l_skip2), (17u8, l_skip1)] {
        a.op("v_cmp_ne_u32", None, &[Arg::V(child_reg), Arg::V(26)]);
        a.op("s_and_saveexec_b64", Some(Arg::S(22)), &[Arg::S(VCC)]);
        a.branch(S_CBRANCH_EXECZ, skip_lbl);
        a.raw(&[0xd834_0000, (u32::from(child_reg) << 8) | 24]);
        a.op("v_add_nc_u32", Some(Arg::V(24)), &[Arg::V(24), Arg::V(30)]);
        a.bind(skip_lbl);
        a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(22)]);
    }
    a.op("v_mov_b32", Some(Arg::V(4)), &[Arg::V(16)]);
    a.bind(l_not_box);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(20)]);

    a.op("s_andn2_b64", Some(Arg::S(EXEC)), &[Arg::S(20), Arg::S(18)]);
    a.branch(S_CBRANCH_EXECZ, l_not_tri);
    a.op("v_rcp_f32", Some(Arg::V(28)), &[Arg::V(17)]);
    a.op("v_mul_f32", Some(Arg::V(29)), &[Arg::V(16), Arg::V(28)]);
    a.op("v_cmp_ge_f32", Some(Arg::S(22)), &[Arg::V(29), Arg::V(3)]);
    a.op("v_cmp_lt_f32", None, &[Arg::V(29), Arg::V(6)]);
    a.op("s_and_b64", Some(Arg::S(VCC)), &[Arg::S(VCC), Arg::S(22)]);
    a.op("s_and_saveexec_b64", Some(Arg::S(22)), &[Arg::S(VCC)]);
    a.branch(S_CBRANCH_EXECZ, l_skip_hit);
    a.op("v_mov_b32", Some(Arg::V(6)), &[Arg::V(29)]);
    // Read PrimitiveIndex from leaf byte offset `((v4 >> 3) << 6) + 0x34 + ((v4 & 1) << 2)`
    a.op("v_and_b32", Some(Arg::V(31)), &[Arg::Lit(0x1fff_fff8), Arg::V(4)]);
    a.op("v_lshlrev_b32", Some(Arg::V(31)), &[Arg::Code(128 + 3), Arg::V(31)]);
    a.op("v_and_b32", Some(Arg::V(27)), &[Arg::Code(128 + 1), Arg::V(4)]);
    a.op("v_lshl_add_u32", Some(Arg::V(31)), &[Arg::V(27), Arg::Code(128 + 2), Arg::V(31)]);
    // global_load_dword v20, v31, s[12:13] offset:0x34
    a.raw(&[0xdc30_8000 | 0x34, (12 << 16) | (20 << 24) | 31]);
    a.op("v_mov_b32", Some(Arg::V(21)), &[Arg::V(29)]);
    a.op("v_mul_f32", Some(Arg::V(22)), &[Arg::V(18), Arg::V(28)]);
    a.op("v_mul_f32", Some(Arg::V(23)), &[Arg::V(19), Arg::V(28)]);
    a.bind(l_skip_hit);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(22)]);
    a.op("v_mov_b32", Some(Arg::V(4)), &[Arg::V(26)]);
    a.bind(l_not_tri);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(20)]);

    a.op("v_cmp_eq_u32", None, &[Arg::V(4), Arg::V(26)]);
    a.op("s_and_saveexec_b64", Some(Arg::S(20)), &[Arg::S(VCC)]);
    a.branch(S_CBRANCH_EXECZ, l_no_pop);
    a.op("v_sub_nc_u32", Some(Arg::V(24)), &[Arg::V(24), Arg::V(30)]);
    a.raw(&[0xd8d8_0000, (4 << 24) | 24]); // ds_read_b32 v4, v24
    a.bind(l_no_pop);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(20)]);

    a.branch(S_BRANCH, l_loop);

    a.bind(l_done);
    a.op("s_mov_b64", Some(Arg::S(EXEC)), &[Arg::S(16)]);
    a.op("v_lshlrev_b32", Some(Arg::V(1)), &[Arg::Code(128 + 4), Arg::V(2)]);
    a.raw(&[0xdc78_8000, (2 << 16) | (20 << 8) | 1]);

    a.bind(l_exit);
    a.finish()
}

fn walk_push_words(root_ptr: u32, ray_count: u32) -> [u32; 64] {
    walk_push_words_at(WALK_NODES, root_ptr, ray_count)
}

fn walk_push_words_at(nodes_addr: u64, root_ptr: u32, ray_count: u32) -> [u32; 64] {
    assert_eq!(nodes_addr & 0xff, 0, "BVH node base address {nodes_addr:#x} must be 256-byte aligned");
    let mut push = [0u32; 64];
    push[0] = WALK_RAYS as u32;
    push[1] = (WALK_RAYS >> 32) as u32;
    push[2] = WALK_OUT as u32;
    push[3] = (WALK_OUT >> 32) as u32;
    push[4] = root_ptr;
    push[5] = 0; // base address is in TITLE_BVH_DESC (push[8..10])
    push[6] = ray_count;
    let base = nodes_addr >> 8;
    push[8] = base as u32;
    push[9] = TITLE_BVH_DESC[1] | ((base >> 32) as u32 & 0xff);
    push[10] = TITLE_BVH_DESC[2];
    push[11] = TITLE_BVH_DESC[3];
    push[12] = nodes_addr as u32;
    push[13] = (nodes_addr >> 32) as u32;
    push
}

fn run_console_bvh64_cpu(bvh_bytes: &[u8], root_ptr: u32, rays: &[RayInput]) -> Vec<[u32; 4]> {
    let code = assemble_console_bvh64_walk();
    let program = Program::new(&code, true).expect("decode console walk");
    let round_page = |n: usize| (n.max(1) + PAGE - 1) & !(PAGE - 1);
    let mut nodes_mem = bvh_bytes.to_vec();
    nodes_mem.resize(round_page(nodes_mem.len()), 0);
    let mut rays_mem = pack_ray_bytes(rays);
    rays_mem.resize(round_page(rays_mem.len()), 0);
    let out_bytes = round_page(rays.len() * 16) as u64;

    let push = walk_push_words(root_ptr, rays.len() as u32);
    let groups = [rays.len().div_ceil(64) as u32, 1, 1];
    let mut shadow = Shadow::new(|addr, dst| {
        if addr >= WALK_NODES && (addr - WALK_NODES) as usize + dst.len() <= nodes_mem.len() {
            let off = (addr - WALK_NODES) as usize;
            dst.copy_from_slice(&nodes_mem[off..off + dst.len()]);
            true
        } else if addr >= WALK_RAYS && (addr - WALK_RAYS) as usize + dst.len() <= rays_mem.len() {
            let off = (addr - WALK_RAYS) as usize;
            dst.copy_from_slice(&rays_mem[off..off + dst.len()]);
            true
        } else if addr >= WALK_OUT && addr + dst.len() as u64 <= WALK_OUT + out_bytes {
            dst.fill(0);
            true
        } else {
            false
        }
    });
    let ran = dispatch::Dispatch::new(&program, &WALK_IO, &push).run(groups, &mut shadow, 1 << 20);
    assert!(ran.stuck.is_none(), "interpreter trapped: {:?}", ran.stuck);
    assert!(!ran.late, "interpreter hit instruction limit");

    let mut out = Vec::with_capacity(rays.len());
    for i in 0..rays.len() {
        let addr = WALK_OUT + (i as u64) * 16;
        let page = addr & !(PAGE as u64 - 1);
        let off = (addr - page) as usize;
        let written = shadow.written.get(&page).expect("missing output page");
        out.push(std::array::from_fn(|w| {
            u32::from_le_bytes(written.bytes[off + 4 * w..off + 4 * w + 4].try_into().unwrap())
        }));
    }
    out
}

fn eval_scene_cpu(scene: &SceneSpec, ray: &RayInput, filter_non_opaque: bool) -> HitOut {
    if !ray.is_vulkan_valid() {
        return HitOut::miss(ray.tmax);
    }
    let mut best_t = f64::from(ray.tmax);
    let mut best = HitOut::miss(ray.tmax);

    for (inst_id, inst) in scene.instances.iter().enumerate() {
        if (u32::from(inst.mask) & ray.cull_mask) == 0 {
            continue;
        }
        let inv = invert_affine_3x4(&inst.transform);
        let orig_obj = transform_point(&inv, ray.origin);
        let dir_obj = transform_dir(&inv, ray.dir);
        let flip_flag = (u32::from(inst.flags) & VK_GEOMETRY_INSTANCE_TRIANGLE_FLIP_FACING_BIT_KHR) != 0;
        let force_no_opaque = (u32::from(inst.flags) & VK_GEOMETRY_INSTANCE_FORCE_NO_OPAQUE_BIT_KHR) != 0;

        let blas = &scene.blases[inst.blas_index];
        for (g_idx, geom) in blas.geoms.iter().enumerate() {
            let effective_opaque = if (ray.ray_flags & RAY_FLAG_OPAQUE) != 0 {
                true
            } else if (ray.ray_flags & RAY_FLAG_NO_OPAQUE) != 0 || force_no_opaque {
                false
            } else {
                geom.opaque
            };

            for (p_idx, tri) in geom.tris.iter().enumerate() {
                let Some((t, u, v, front_obj)) =
                    intersect_tri_f64(orig_obj, dir_obj, tri, f64::from(ray.tmin), best_t)
                else {
                    continue;
                };
                // Object-space transform already reflects handedness when det(transform) < 0.
                let front = front_obj ^ flip_flag;
                if (ray.ray_flags & RAY_FLAG_CULL_BACK_FACING) != 0 && !front {
                    continue;
                }
                if !effective_opaque {
                    if !filter_non_opaque {
                        continue;
                    }
                    let mf = scene.material_flags(inst.sbt_offset, g_idx as u32);
                    let accept = (mf & MAT_FLAG_OPAQUE) != 0
                        || ((mf & MAT_FLAG_FRONT_ONLY) != 0 && front);
                    if !accept {
                        continue;
                    }
                }
                best_t = t;
                best = HitOut {
                    prim_id: p_idx as u32,
                    t_bits: (t as f32).to_bits(),
                    u_bits: (u as f32).to_bits(),
                    v_bits: (v as f32).to_bits(),
                    geom_idx: g_idx as u32,
                    custom_idx: inst.custom_index,
                    sbt_offset: inst.sbt_offset,
                    flags: 1 | (u32::from(front) << 1) | ((inst_id as u32 & 0xff) << 8),
                };
            }
        }
    }
    best
}

fn build_single_blas_scene(tri_count: usize) -> (SceneSpec, ConsoleBvh4) {
    let mut rng = Rng::new(0x51a7_93c0_0001);
    let mut tris = Vec::with_capacity(tri_count);
    for _ in 0..tri_count {
        let cx = rng.range(-8.0, 8.0);
        let cy = rng.range(-8.0, 8.0);
        let cz = rng.range(4.0, 22.0);
        let s = rng.range(0.8, 2.2);
        let v0 = [cx, cy, cz];
        let v1 = [cx + s, cy + rng.range(-0.4, 0.4), cz + rng.range(-0.3, 0.3)];
        let v2 = [cx + rng.range(-0.4, 0.4), cy + s, cz + rng.range(-0.3, 0.3)];
        tris.push([v0, v1, v2]);
    }
    let blas = BlasSpec {
        geoms: vec![BlasGeomSpec { tris, opaque: true }],
    };
    let console = build_console_blas(&blas);
    let scene = SceneSpec {
        blases: vec![blas],
        instances: vec![InstanceSpec {
            blas_index: 0,
            transform: identity_3x4(0.0, 0.0, 0.0),
            custom_index: 0,
            mask: 0xff,
            sbt_offset: 0,
            flags: 0,
        }],
        materials: SceneSpec::build_material_buffer(&[MAT_FLAG_OPAQUE]),
    };
    (scene, console)
}

fn gen_scene_rays(seed: u64, count: usize, cull_mask: u32, ray_flags: u32, tmax: f32) -> Vec<RayInput> {
    let mut rng = Rng::new(seed);
    (0..count)
        .map(|_| {
            let origin = [rng.range(-6.0, 6.0), rng.range(-5.0, 6.0), rng.range(-3.0, 0.5)];
            let target = [rng.range(-5.5, 5.5), rng.range(-4.5, 5.5), rng.range(3.0, 11.0)];
            let dir = normalize3(sub3(target, origin));
            RayInput::new(origin, dir, 0.001, tmax, cull_mask, ray_flags)
        })
        .collect()
}

#[test]
fn offline_console_bvh4_decode_and_interpreter_sanity() {
    let (scene, console) = build_single_blas_scene(48);
    assert_eq!(console.leaf_count, 48);

    let decoded = extract_triangles(&console.bytes).expect("decode console BLAS");
    assert_eq!(decoded.geometries.len(), 1);
    assert_eq!(decoded.geometries[0].triangle_count(), 48);

    let rays = gen_scene_rays(0x1111, 64, 0xff, RAY_FLAG_OPAQUE, 64.0);
    let interp = run_console_bvh64_cpu(&console.bytes, console.root_ptr, &rays);
    let mut hits = 0usize;
    for (i, r) in rays.iter().enumerate() {
        let want = eval_scene_cpu(&scene, r, false);
        let got_hit = interp[i][0] != MISS;
        assert_eq!(got_hit, want.is_hit(), "offline ray {i}: hit mismatch");
        if got_hit {
            hits += 1;
            assert_eq!(interp[i][0], want.prim_id, "offline ray {i}: prim mismatch");
            assert!(near(f32::from_bits(interp[i][1]), want.t(), 1e-4));
        }
    }
    assert!(hits > 10, "expected meaningful hit rate, got {hits}/64");
}
