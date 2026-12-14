use std::process::ExitCode;
use std::time::Instant;

#[path = "intersect/memory.rs"]
mod memory;
use memory::{Memory, Regions};

use pengvin_gpu::vk::ffi::*;
use pengvin_gpu::vk::harness::{Held, Runner, Seen};
use pengvin_gpu::vk::{VkBufferAlloc, VkContext, VkError};
use pengvin_shader::gfx10::exec::Program;
use pengvin_shader::harness::asm::{Arg, END, Mods, assemble};
use pengvin_shader::harness::dispatch::{self, PAGE, Shadow};
use pengvin_shader::native::ComputeIo;
use pengvin_shader::{HostGfx, RayNodes, ShaderOptions, ShaderStage, Target, translate_gfx10_to_spirv};

const USAGE: &str = "intersect [--every] [--lowered] [GROUP...]
  intersect --host-rt [--rays N] [--iters N] [--warmup N] [--every] [--only-cpu]
  image_bvh64_intersect_ray and image_bvh_intersect_ray on this card, the console's code through
  our translation, against the interpreter's model of the instruction: hand-made nodes in the
  console's layout (box32, box16, triangles of each kind, instance and user kinds), rays that hit
  and miss, with the descriptor as the title writes it and as our translation hands it to this
  card; then the stack the title's traversals keep in LDS (ds_write_b32 pushes, ds_wrxchg_rtn_b32
  pops), group \"stack\"; every group whose name holds one of GROUP, all without; --every shows
  each ray's words and not only the first that differ; --lowered translates the intersection as
  RayNodes::Lowered (#755 U13), in SPIR-V with no RADV.bvh64, as for a card that cannot read the
  nodes; it also runs on a TitleMemory::Rebased host, whose driver maps no memory at chosen
  addresses: the nodes and rays are then in an arena the translation rebases its addresses into.
  --host-rt exercises pengvin_gpu::host_rt::HostRtEngine end-to-end (prebuild, indexed R16/R32
  BLAS + aligned/unaligned 3x4 transforms, Quant24+Meshlet+flip-winding decode, ALLOW_UPDATE ->
  PERFORM_UPDATE refit, ALLOW_COMPACTION -> COMPACT + CLONE copy, REHYDRATE, and multi-instance
  TLAS remap) against the CPU GFX10 interpreter and RADV bvh64 on identical geometry and rays.

intersect --walk [--triangles N] [--rays N] [--diff-rays N] [--iters N] [--warmup N] [--every] [--only-cpu] [--no-ray-query]
  build one deterministic triangle scene and compare full closest-hit traversal across:
    (a) the CPU GFX10 interpreter walking console BVH4 nodes,
    (b) the same GFX10 walk translated to RADV bvh64 on the card, and
    (c) a VK_KHR_ray_query compute walk over a host BLAS/TLAS built from the same triangles;
  reports per-ray agreement, the first differing ray (or all with --every), and ns/ray for each";

const NODES: u64 = 0x10_0000_0000;
const RAYS: u64 = 0x10_0100_0000;
const OUT: u64 = 0x10_0200_0000;
const BYTES: usize = 64 << 10;
const TITLE: [u32; 4] = [0, 0x8000_0000, 0xffff_ffff, 0x8900_03ff];
const MISS: u32 = u32::MAX;
const STACK_IO: ComputeIo = ComputeIo { rsrc2: 12 << 1 | 8 << 15, threads: [64, 1, 1] };
const RAY_IO: ComputeIo = ComputeIo { rsrc2: 12 << 1, threads: [64, 1, 1] };
/// A slab's plane, an inverse direction and their product rounded toward zero, a step below the
/// product rounded to nearest: with that as `tmax` the lowering hits only where the card's `Fma`
/// is fused (`ray_nodes.rs`).
const STEPS: [(u32, u32, u32); 2] = [(0x3f80_0001, 0x3fc0_0000, 0x3fc0_0001), (0x3f80_0800, 0x3f80_0c00, 0x3f80_1400)];

struct Rng(u32);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn within(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * ((self.next() >> 8) as f32 / 16_777_216.0)
    }
}

#[derive(Clone, Copy)]
struct Ray {
    tmax: f32,
    origin: [f32; 3],
    dir: [f32; 3],
}

fn put(nodes: &mut [u8], at: usize, words: &[u32]) {
    for (k, w) in words.iter().enumerate() {
        nodes[at + 4 * k..at + 4 * k + 4].copy_from_slice(&w.to_le_bytes());
    }
}

fn half(x: f32) -> u16 {
    pengvin_shader::gfx10::exec::num::f32_to_f16(x, false)
}

type Boxes = [(u32, [f32; 3], [f32; 3]); 4];

fn box32(nodes: &mut [u8], at: usize, boxes: &Boxes) {
    let mut words: Vec<u32> = boxes.iter().map(|b| b.0).collect();
    for (_, low, high) in boxes {
        words.extend(low.iter().chain(high).map(|x| x.to_bits()));
    }
    words.extend([0; 4]);
    put(nodes, at, &words);
}

fn box16(nodes: &mut [u8], at: usize, boxes: &Boxes) {
    put(nodes, at, &boxes.map(|b| b.0));
    for (i, (_, low, high)) in boxes.iter().enumerate() {
        for (c, x) in low.iter().chain(high).enumerate() {
            let to = at + 16 + 12 * i + 2 * c;
            nodes[to..to + 2].copy_from_slice(&half(*x).to_le_bytes());
        }
    }
}

fn triangles(nodes: &mut [u8], at: usize, corners: &[[f32; 3]; 5], id: u32) {
    let mut words: Vec<u32> = corners.iter().flatten().map(|x| x.to_bits()).collect();
    words.push(id);
    put(nodes, at, &words);
}

fn scene() -> Vec<u8> {
    let mut nodes = vec![0u8; BYTES];
    let cube = |x: f32, y: f32| ([x, y - 1.0, -1.0], [x + 1.0, y + 1.0, 1.0]);
    let apart: Boxes = [
        (0x2000_0305, cube(6.0, 0.0).0, cube(6.0, 0.0).1),
        (0x4000_0100, cube(2.0, 0.0).0, cube(2.0, 0.0).1),
        (0x8000_0406, cube(8.0, 0.0).0, cube(8.0, 0.0).1),
        (0x0000_0204, cube(4.0, 0.0).0, cube(4.0, 0.0).1),
    ];
    let odd: Boxes = [
        (0x1000_0505, cube(4.0, 0.0).0, cube(4.0, 0.0).1),
        (0x0000_0600, [f32::NAN, -1.0, -1.0], [3.0, 1.0, 1.0]),
        (MISS, cube(1.0, 0.0).0, cube(1.0, 0.0).1),
        (0xe000_0707, cube(4.0, 0.0).0, cube(4.0, 0.0).1),
    ];
    let nested: Boxes = [
        (0x0000_0805, [-8.0, -8.0, -8.0], [8.0, 8.0, 8.0]),
        (0x0000_0905, [-4.0, -4.0, -4.0], [4.0, 4.0, 4.0]),
        (0x0000_0a05, [-2.0, -2.0, -2.0], [2.0, 2.0, 2.0]),
        (0x0000_0b05, [1.0, 1.0, 1.0], [1.5, 1.5, 1.5]),
    ];
    let hollow: Boxes = [
        (0x0000_0c05, [f32::NAN; 3], [f32::NAN; 3]),
        (0x0000_0d05, [2.0, -1.0, f32::NAN], [3.0, 1.0, 1.0]),
        (0x0000_0e05, [2.0, -1.0, -1.0], [3.0, f32::NAN, 1.0]),
        (0x0000_0f05, [3.0, 1.0, 1.0], [2.0, -1.0, -1.0]),
    ];
    box32(&mut nodes, 0x500, &hollow);
    box16(&mut nodes, 0x580, &hollow);
    let open: Boxes = [
        (0x0000_1005, [f32::NAN; 3], [3.0, 1.0, 1.0]),
        (0x0000_1105, [2.0, -1.0, -1.0], [f32::NAN; 3]),
        (0x0000_1205, [f32::NAN, f32::NAN, -1.0], [3.0, 1.0, 1.0]),
        (0x0000_1305, [2.0, -1.0, -1.0], [3.0, f32::NAN, f32::NAN]),
    ];
    box32(&mut nodes, 0x5c0, &open);
    let shuffled: Boxes = [
        (0x0000_1405, [-2.0, -2.0, -2.0], [2.0, 2.0, 2.0]),
        (0x0000_1505, [-8.0, -8.0, -8.0], [8.0, 8.0, 8.0]),
        (0x0000_1605, [1.0, 1.0, 1.0], [1.5, 1.5, 1.5]),
        (0x0000_1705, [-4.0, -4.0, -4.0], [4.0, 4.0, 4.0]),
    ];
    box32(&mut nodes, 0x640, &shuffled);
    for pattern in 0..16usize {
        let tied: Boxes = std::array::from_fn(|i| {
            let (low, high) = if pattern >> i & 1 == 1 { cube(4.0, 0.0) } else { cube(4.0, 100.0) };
            (0x0000_2005 + ((pattern as u32) << 8) + ((i as u32) << 4), low, high)
        });
        box32(&mut nodes, 0x800 + 0x80 * pattern, &tied);
    }
    for (k, (plane, _, _)) in STEPS.into_iter().enumerate() {
        let open = ([f32::from_bits(plane), -1e30, -1e30], [1e30; 3]);
        let alone: Boxes = std::array::from_fn(|i| (if i == 0 { 0x0000_3005 + ((k as u32) << 8) } else { MISS }, open.0, open.1));
        box32(&mut nodes, 0x1000 + 0x80 * k, &alone);
    }
    box32(&mut nodes, 0x000, &apart);
    box32(&mut nodes, 0x080, &odd);
    box32(&mut nodes, 0x100, &nested);
    box16(&mut nodes, 0x180, &apart);
    box16(&mut nodes, 0x1c0, &odd);
    box16(&mut nodes, 0x200, &nested);
    let corners = [[3.0, -1.0, -1.0], [3.0, 1.0, -1.0], [3.0, 0.0, 1.0], [4.0, 2.0, 1.5], [2.5, -2.0, 1.5]];
    triangles(&mut nodes, 0x240, &corners, 0x0909_0909);
    for axis in 0..3 {
        let turned = corners.map(|p| -> [f32; 3] { std::array::from_fn(|c| p[(c + 3 - axis) % 3]) });
        triangles(&mut nodes, 0x700 + 0x40 * axis, &turned, 0x09);
    }
    for (k, id) in [0x04u32, 0x06, 0x02, 0x01, 0x08, 0x0f, 0x00, 0x89].into_iter().enumerate() {
        triangles(&mut nodes, 0x280 + 0x40 * k, &corners, id);
    }
    nodes
}

fn rays(rng: &mut Rng, count: usize, toward: [f32; 3], spread: f32) -> Vec<Ray> {
    let limits = [1000.0, 1000.0, -1.0, 3.5, 0.5, f32::INFINITY, 0.0, 7.25];
    (0..count)
        .map(|k| {
            let origin = if k % 8 == 7 { [rng.within(-1.0, 9.0), rng.within(-1.5, 1.5), rng.within(-1.5, 1.5)] } else { [rng.within(-3.0, 0.0), rng.within(-2.5, 2.5), rng.within(-2.5, 2.5)] };
            let aim = [toward[0] + rng.within(-spread, spread), toward[1] + rng.within(-spread, spread), toward[2] + rng.within(-spread, spread)];
            let mut dir = match k % 16 {
                3 => [1.0, 0.0, 0.0],
                5 => [-1.0, 0.0, 0.0],
                9 => [0.0, 1.0, 0.0],
                11 => [0.5, 0.0, 0.5],
                _ => [aim[0] - origin[0], aim[1] - origin[1], aim[2] - origin[2]],
            };
            if k % 32 == 13 {
                dir = dir.map(|x| -x);
            }
            let origin = if k % 16 == 3 { [origin[0], (origin[1] * 2.0).round() / 2.0, (origin[2] * 2.0).round() / 2.0] } else { origin };
            Ray { tmax: limits[k / 3 % limits.len()], origin, dir }
        })
        .collect()
}

struct Group {
    name: String,
    wide: bool,
    masked: bool,
    pointer: u32,
    rays: Vec<Ray>,
    floats: bool,
}

fn groups() -> Vec<Group> {
    let mut rng = Rng(0x2545_f491);
    let mut out = Vec::new();
    let mut add = |name: &str, pointer: u32, rays: Vec<Ray>, floats: bool| {
        for (wide, masked) in [(true, false), (true, true), (false, true)] {
            let instruction = if wide { "bvh64" } else { "bvh" };
            let descriptor = if masked { "as translated for this card" } else { "as the title writes it" };
            out.push(Group { name: format!("{name}, {instruction}, descriptor {descriptor}"), wide, masked, pointer, rays: rays.clone(), floats });
        }
    };
    for (name, at) in [("box32 apart", 0x000u32), ("box32 inactive, invalid and equal children", 0x080), ("box32 nested", 0x100)] {
        add(name, at >> 3 | 5, rays(&mut rng, 256, [9.0, 0.0, 0.0], 3.0), false);
    }
    for (name, at) in [("box16 apart", 0x180u32), ("box16 inactive, invalid and equal children", 0x1c0), ("box16 nested", 0x200)] {
        add(name, at >> 3 | 4, rays(&mut rng, 256, [9.0, 0.0, 0.0], 3.0), false);
    }
    add("box32 with NaN and inverted corners", 0x500 >> 3 | 5, rays(&mut rng, 256, [9.0, 0.0, 0.0], 3.0), false);
    add("box16 with NaN and inverted corners", 0x580 >> 3 | 4, rays(&mut rng, 256, [9.0, 0.0, 0.0], 3.0), false);
    add("box32 with NaN corners on one side", 0x5c0 >> 3 | 5, rays(&mut rng, 256, [9.0, 0.0, 0.0], 3.0), false);
    add("box32 nested in another order", 0x640 >> 3 | 5, rays(&mut rng, 256, [9.0, 0.0, 0.0], 3.0), false);
    for pattern in 1..16u32 {
        let through: Vec<Ray> = (0..8).map(|k| Ray { tmax: 1000.0, origin: [-1.0 - k as f32, 0.25, 0.25], dir: if k % 2 == 0 { [1.0, 0.0, 0.0] } else { [2.0, 0.03125, 0.0] } }).collect();
        add(&format!("box32 equal distances, children {pattern:04b}"), (0x800 + 0x80 * pattern) >> 3 | 5, through, false);
    }
    for axis in 0..3usize {
        let turned = |p: [f32; 3]| -> [f32; 3] { std::array::from_fn(|c| p[(c + 3 - axis) % 3]) };
        let mut edges = Vec::new();
        for point in [[0.0, -1.0], [0.5, 0.0], [-0.5, 0.0], [-1.0, -1.0], [1.0, -1.0], [0.0, 1.0], [0.0, 0.0], [0.25, -0.5]] {
            for (from, dir) in [(0.0, [1.0, 0.0, 0.0]), (8.0, [-1.0, 0.0, 0.0]), (1.0, [2.0, 0.0, 0.0])] {
                edges.push(Ray { tmax: 1000.0, origin: turned([from, point[0], point[1]]), dir: turned(dir) });
            }
            for (from, dir) in [([1.0, -1.0, -0.5], [2.0, 1.0, 0.5]), ([5.0, -1.0, 0.5], [-2.0, 1.0, -0.5]), ([1.0, 1.0, 0.5], [2.0, -1.0, -0.5]), ([5.0, 1.0, -0.5], [-2.0, -1.0, 0.5])] {
                edges.push(Ray { tmax: 1000.0, origin: turned([from[0], point[0] + from[1], point[1] + from[2]]), dir: turned(dir) });
            }
        }
        add(&format!("triangle across axis {axis} on its edges and corners"), (0x700 + 0x40 * axis as u32) >> 3, edges, true);
    }
    for kind in 0..4u32 {
        add(&format!("triangle kind {kind}"), 0x240 >> 3 | kind, rays(&mut rng, 256, [3.0, 0.0, 0.0], 2.5), true);
    }
    for (k, id) in [0x04u32, 0x06, 0x02, 0x01, 0x08, 0x0f, 0x00, 0x89].into_iter().enumerate() {
        add(&format!("triangle kind 0 with id {id:#04x}"), (0x280 + 0x40 * k as u32) >> 3, rays(&mut rng, 64, [3.0, 0.0, 0.0], 1.0), true);
    }
    for (k, (plane, inv, product)) in STEPS.into_iter().enumerate() {
        let dir = [1.0 / f32::from_bits(inv), 1.0, 1.0];
        let at_and_under = [product, product - 1].map(|tmax| Ray { tmax: f32::from_bits(tmax), origin: [0.0; 3], dir });
        add(&format!("box32 slab product {plane:#x} * {inv:#x} a step under its nearest"), (0x1000 + 0x80 * k as u32) >> 3 | 5, at_and_under.to_vec(), false);
    }
    add("instance kind over a box32", 6, rays(&mut rng, 64, [9.0, 0.0, 0.0], 3.0), false);
    add("user kind over a box32", 7, rays(&mut rng, 64, [9.0, 0.0, 0.0], 3.0), false);
    add("instance kind over a triangle", 0x240 >> 3 | 6, rays(&mut rng, 64, [3.0, 0.0, 0.0], 2.5), false);
    add("user kind over a triangle", 0x240 >> 3 | 7, rays(&mut rng, 64, [3.0, 0.0, 0.0], 2.5), false);
    out
}

fn code(wide: bool) -> Vec<u8> {
    let shift = |to: u8, by: u16| assemble("v_lshlrev_b32", Some(Arg::V(to)), &[Arg::Code(128 + by), Arg::V(0)], Mods::default()).expect("v_lshlrev_b32");
    let load = |to: u32, offset: u32| vec![0xdc38_8000 | offset, to << 24 | 1];
    let intersect = if wide { vec![0xf19c_8f01, 0x0002_0004] } else { vec![0xf198_8f01, 0x0002_0004] };
    let store = vec![0xdc78_8000, 2 << 16 | 20];
    [shift(1, 6), shift(20, 4), load(4, 0), load(8, 16), load(12, 32), intersect, store, vec![END]].iter().flatten().flat_map(|w| w.to_le_bytes()).collect()
}

fn record(group: &Group, ray: &Ray, nodes: u64) -> [u32; 16] {
    let inv = ray.dir.map(|x| 1.0 / x);
    let mut words = Vec::with_capacity(16);
    if group.wide {
        let pointer = (nodes >> 3) + u64::from(group.pointer);
        words.extend([pointer as u32, (pointer >> 32) as u32]);
    } else {
        words.push(group.pointer);
    }
    words.push(ray.tmax.to_bits());
    words.extend(ray.origin.iter().chain(&ray.dir).chain(&inv).map(|x| x.to_bits()));
    words.resize(16, 0);
    words.try_into().unwrap()
}

fn ray_input(group: &Group, rays: &[Ray], nodes: u64, input: &mut [u32]) {
    // All 64 lanes execute the intersection. Padding with zero would make bvh64 read node 0.
    let last = rays.last().expect("a nonempty ray batch");
    for (lane, words) in input.as_chunks_mut::<16>().0.iter_mut().enumerate() {
        words.copy_from_slice(&record(group, rays.get(lane).unwrap_or(last), nodes));
    }
}

fn io_push(regions: Regions) -> [u32; 64] {
    let mut push = [0u32; 64];
    push[..4].copy_from_slice(&[
        regions.rays as u32,
        (regions.rays >> 32) as u32,
        regions.out as u32,
        (regions.out >> 32) as u32,
    ]);
    push
}

fn ray_push(group: &Group, regions: Regions) -> [u32; 64] {
    let mut push = io_push(regions);
    push[8..12].copy_from_slice(&TITLE);
    if !group.wide {
        push[8] = (regions.nodes >> 8) as u32;
        push[9] |= (regions.nodes >> 40) as u32;
    }
    push
}

fn stack() -> Vec<u8> {
    let shift = |to: u8, by: u16| assemble("v_lshlrev_b32", Some(Arg::V(to)), &[Arg::Code(128 + by), Arg::V(0)], Mods::default()).expect("v_lshlrev_b32");
    let copy = |to: u8, from: Arg| assemble("v_mov_b32", Some(Arg::V(to)), &[from], Mods::default()).expect("v_mov_b32");
    let write = |data: u32, offset: u32| vec![0xd834_0000 | offset, data << 8 | 1];
    let swap = |to: u32, addr: u32, data: u32, offset: u32| vec![0xd8b4_0000 | offset, to << 24 | data << 8 | addr];
    let read = |to: u32, offset: u32| vec![0xd8d8_0000 | offset, to << 24 | 1];
    let store = |from: u32, offset: u32| vec![0xdc78_8000 | offset, 2 << 16 | from << 8 | 2];
    [
        shift(1, 6),
        shift(2, 5),
        vec![0xdc38_8000, 4 << 24 | 1],
        write(4, 0),
        write(5, 4),
        write(6, 8),
        copy(8, Arg::Code(193)),
        swap(9, 1, 8, 4),
        swap(10, 1, 7, 4),
        swap(11, 1, 8, 4),
        read(12, 8),
        copy(13, Arg::V(1)),
        swap(13, 13, 8, 0),
        read(14, 0),
        read(15, 4),
        read(16, 8),
        store(9, 0),
        store(13, 16),
        vec![END],
    ]
    .iter()
    .flatten()
    .flat_map(|w| w.to_le_bytes())
    .collect()
}

fn shader_options(io: ComputeIo, target: Target) -> ShaderOptions {
    ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        vgprs: 32,
        workgroup_size: io.threads,
        lds_bytes: io.lds_bytes(),
        user_sgpr_count: 12,
        compute_rsrc2: io.rsrc2,
        target,
        ..ShaderOptions::default()
    }
}

fn stacked(runner: &Runner, target: Target, memory: &mut Memory) -> bool {
    let regions = memory.regions();
    let code = stack();
    let program = Program::new(&code, true).expect("the stack program decodes");
    let names: Vec<&str> = program.insts.iter().filter_map(|i| i.name()).collect();
    assert!(["ds_write_b32", "ds_wrxchg_rtn_b32", "ds_read_b32", "global_store_dwordx4"].iter().all(|n| names.contains(n)), "{names:?}");
    let io = STACK_IO;
    let options = shader_options(io, target);
    let compiled = translate_gfx10_to_spirv(&code, &options).expect("the stack program translates");
    let pipeline = runner
        .pipeline_for_target(&compiled.words, true, &options.target)
        .expect("the stack program builds");
    let push = io_push(regions);
    let mut rng = Rng(0x1234_5677);
    let input = memory.input();
    for (k, word) in input.iter_mut().enumerate() {
        *word = if k % 5 == 0 { u32::MAX } else { rng.next() };
    }
    memory.output().fill(0x5a5a_5a5a);
    let mut shadow = Shadow::new(|addr, out| memory.read(addr, out));
    let ran = dispatch::Dispatch::new(&program, &io, &push).run([1, 1, 1], &mut shadow, 1 << 16);
    if let Some(stuck) = &ran.stuck {
        println!("stack: the interpreter stopped: {}", stuck.trap);
        return false;
    }
    let written = shadow.written.get(&regions.out).expect("the interpreter stored its results");
    let model: Vec<u32> = written.bytes[..64 * 32].as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
    memory.dispatch(runner, pipeline, &push);
    let output = memory.output();
    runner.destroy(pipeline);
    let wrong: Vec<usize> = (0..64 * 8).filter(|&k| model[k] != output[k]).collect();
    println!("stack (three pushes, exchanges with -1 and a value, one whose result takes the address register): 64 lanes, {} of 512 words the same", 512 - wrong.len());
    for &k in wrong.iter().take(6) {
        println!("  lane {} word {}: the model {:08x}, the card {:08x}", k / 8, k % 8, model[k], output[k]);
    }
    wrong.is_empty()
}

fn quotients(words: [u32; 4]) -> Option<[f32; 3]> {
    let [t, det, i, j] = words.map(f32::from_bits);
    (t / det).is_finite().then(|| [t / det, i / det, j / det])
}

fn near(a: f32, b: f32) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-4 * a.abs().max(b.abs()).max(1.0)
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--host-rt") {
        host_rt_check::run(&args);
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--walk") {
        let cfg = walk::parse_args(&args);
        return if walk::run(&cfg) { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    let every = args.iter().any(|a| a == "--every");
    let lowered = args.iter().any(|a| a == "--lowered");
    args.retain(|a| a != "--every" && a != "--lowered");
    if args.iter().any(|a| a.starts_with('-')) {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let ctx = VkContext::global().expect("Vulkan");
    let host = ctx.host().generation().unwrap_or(HostGfx::Gfx12);
    let rebased = lowered && !ctx.host().provider.shows_device_memory;
    let target = if rebased {
        let target = ctx
            .host()
            .shader_target()
            .expect("a compute target for this host");
        Target {
            addresses: pengvin_shader::Addresses::Rebased,
            descriptors: pengvin_shader::Descriptors::Indexed,
            ray_nodes: RayNodes::Lowered,
            ..target
        }
    } else {
        ctx.host().shader_facts.target(host)
    };
    let (mut memory, runner) = Memory::new(ctx, rebased);
    let regions = memory.regions();
    let nodes = if lowered { "lowered" } else { "read by the card" };
    if rebased {
        println!(
            "{}: {:?}, {:?}, {:?}",
            ctx.device_name, target.addresses, target.descriptors, target.wave64
        );
    }
    println!("this card is {:?}, ray nodes {nodes}; the title's descriptor is {TITLE:08x?}", target.gfx);

    let (mut same, mut differ) = (0, 0);
    for group in groups().iter().filter(|g| args.is_empty() || args.iter().any(|a| g.name.contains(a.as_str()))) {
        let code = code(group.wide);
        let program = Program::new(&code, true).expect("the test program decodes");
        let expected = if group.wide { "image_bvh64_intersect_ray" } else { "image_bvh_intersect_ray" };
        assert!(program.insts.iter().any(|i| i.name() == Some(expected)) && program.insts.iter().any(|i| i.name() == Some("global_store_dwordx4")));
        // GFX11 passes the BVH descriptor through for the native raw control.
        let options = shader_options(RAY_IO, Target {
            gfx: if rebased || group.masked { target.gfx } else { HostGfx::Gfx11 },
            ray_nodes: if lowered { RayNodes::Lowered } else { RayNodes::Native },
            ..target
        });
        let compiled = translate_gfx10_to_spirv(&code, &options).expect("the test program translates");
        let pipeline = runner.pipeline_for_target(&compiled.words, true, &options.target).expect("the test program builds");
        let push = ray_push(group, regions);

        let (mut equal, mut verdicts, mut close, mut lines) = (0, 0, 0, Vec::new());
        for (batch, chunk) in group.rays.chunks(64).enumerate() {
            let input = memory.input();
            ray_input(group, chunk, regions.nodes, input);
            memory.output()[..64 * 4].fill(0x5a5a_5a5a);
            let mut shadow = Shadow::new(|addr, out| memory.read(addr, out));
            let ran = dispatch::Dispatch::new(&program, &RAY_IO, &push).run([1, 1, 1], &mut shadow, 1 << 16);
            if let Some(stuck) = &ran.stuck {
                println!("{}: the interpreter stopped: {}", group.name, stuck.trap);
                differ += 1;
                break;
            }
            let written = shadow.written.get(&regions.out).expect("the interpreter stored its results");
            let model: Vec<u32> = written.bytes[..PAGE.min(64 * 16)].as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
            memory.dispatch(&runner, pipeline, &push);
            let output = memory.output();
            for (k, ray) in chunk.iter().enumerate() {
                let ours: [u32; 4] = model[4 * k..4 * k + 4].try_into().unwrap();
                let card: [u32; 4] = output[4 * k..4 * k + 4].try_into().unwrap();
                let bits = ours == card;
                let (verdict, values) = if group.floats {
                    match (quotients(ours), quotients(card)) {
                        (Some(a), Some(b)) => (true, (0..3).all(|c| near(a[c], b[c])) && (ours[1] >> 31) == (card[1] >> 31)),
                        (None, None) => (true, true),
                        _ => (false, false),
                    }
                } else {
                    (ours.map(|w| w == MISS) == card.map(|w| w == MISS), bits)
                };
                equal += usize::from(bits);
                verdicts += usize::from(verdict);
                close += usize::from(values);
                if every || !(bits || group.floats && values) && lines.len() < 4 {
                    lines.push(format!(
                        "  ray {}: tmax {} from {:?} along {:?}: the model {ours:08x?}, the card {card:08x?}",
                        batch * 64 + k,
                        ray.tmax,
                        ray.origin,
                        ray.dir
                    ));
                }
            }
        }
        runner.destroy(pipeline);
        let total = group.rays.len();
        let agrees = if group.floats { close == total } else { equal == total };
        if group.floats {
            println!("{}: {total} rays, {verdicts} with the same hit or miss, {close} with the same distance and barycentrics to 1e-4, {equal} the same bits", group.name);
        } else {
            println!("{}: {total} rays, {equal} with the same four words, {verdicts} with the same children hit", group.name);
        }
        for line in lines {
            println!("{line}");
        }
        if agrees { same += 1 } else { differ += 1 }
    }
    if args.is_empty() || args.iter().any(|a| a == "stack") {
        if stacked(&runner, target, &mut memory) { same += 1 } else { differ += 1 }
    }
    println!("{same} groups agree, {differ} differ");
    // Returned, not exited with, so that the memory's handles are destroyed on a difference too.
    if differ > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

mod walk {
    use super::*;

    /// 32 GiB-aligned base inside `(4 MiB, 128 GiB)` so `(WALK_NODES >> 3) as u32 == 0` and
    /// every 64-bit node pointer is simply `(WALK_NODES >> 35) << 32 | rel_ptr`.
    pub const WALK_NODES: u64 = 0x18_0000_0000;
    pub const WALK_RAYS: u64 = 0x18_2000_0000;
    pub const WALK_OUT: u64 = 0x18_4000_0000;
    const _: () = assert!((WALK_NODES >> 3) as u32 == 0);

    /// 14 user SGPRs (`s[0..14]`), `tgid_x` in `s14`, 16 KiB LDS (64 stack slots × 64 lanes × 4 B).
    pub const WALK_IO: ComputeIo = ComputeIo { rsrc2: (14 << 1) | (1 << 7) | (32 << 15), threads: [64, 1, 1] };
    const STACK_SLOTS: usize = 64;
    const TRI_ID_UV: u32 = 0x09; // barycentric weights: (v1, v2) matching Vulkan ray-query (u, v)

    pub struct Config {
        pub triangles: usize,
        pub rays: usize,
        pub diff_rays: usize,
        pub iters: u32,
        pub warmup: u32,
        pub every: bool,
        pub only_cpu: bool,
        pub no_ray_query: bool,
    }

    pub fn parse_args(args: &[String]) -> Config {
        let mut triangles = 1024usize;
        let mut rays = 4096usize;
        let mut diff_rays: Option<usize> = None;
        let mut iters = 20u32;
        let mut warmup = 4u32;
        let mut every = false;
        let mut only_cpu = false;
        let mut no_ray_query = false;
        let mut i = 0;
        let take_usize = |args: &[String], i: &mut usize, flag: &str| -> usize {
            *i += 1;
            args.get(*i).and_then(|v| v.parse().ok()).unwrap_or_else(|| {
                eprintln!("{flag} requires an integer\n{USAGE}");
                std::process::exit(2);
            })
        };
        while i < args.len() {
            match args[i].as_str() {
                "--walk" => {}
                "--every" => every = true,
                "--only-cpu" => only_cpu = true,
                "--no-ray-query" => no_ray_query = true,
                "--triangles" => triangles = take_usize(args, &mut i, "--triangles").max(1),
                "--rays" => rays = take_usize(args, &mut i, "--rays").max(1),
                "--diff-rays" => diff_rays = Some(take_usize(args, &mut i, "--diff-rays").max(1)),
                "--iters" => iters = take_usize(args, &mut i, "--iters").max(1) as u32,
                "--warmup" => warmup = take_usize(args, &mut i, "--warmup") as u32,
                other => {
                    eprintln!("unknown option {other}\n{USAGE}");
                    std::process::exit(2);
                }
            }
            i += 1;
        }
        let diff_rays = diff_rays.unwrap_or_else(|| rays.min(4096)).min(rays);
        Config { triangles, rays, diff_rays, iters, warmup, every, only_cpu, no_ray_query }
    }

    #[derive(Clone, Copy, Debug)]
    pub struct Aabb {
        pub min: [f32; 3],
        pub max: [f32; 3],
    }

    impl Aabb {
        fn empty() -> Self {
            Self { min: [f32::INFINITY; 3], max: [f32::NEG_INFINITY; 3] }
        }

        fn expand_point(&mut self, p: [f32; 3]) {
            for c in 0..3 {
                self.min[c] = self.min[c].min(p[c]);
                self.max[c] = self.max[c].max(p[c]);
            }
        }

        fn expand(&mut self, other: &Self) {
            self.expand_point(other.min);
            self.expand_point(other.max);
        }

        fn of_tri(tri: &[[f32; 3]; 3]) -> Self {
            let mut b = Self::empty();
            for &p in tri {
                b.expand_point(p);
            }
            b
        }

        fn centroid(&self) -> [f32; 3] {
            [0.5 * (self.min[0] + self.max[0]), 0.5 * (self.min[1] + self.max[1]), 0.5 * (self.min[2] + self.max[2])]
        }
    }

    pub struct ConsoleBvh4 {
        pub bytes: Vec<u8>,
        pub root_ptr: u32,
        pub internal_nodes: usize,
        pub max_depth: usize,
    }

    pub fn build_triangles(count: usize) -> Vec<[[f32; 3]; 3]> {
        let mut rng = Rng(0x6540_2026);
        let mut tris = Vec::with_capacity(count);
        for k in 0..count {
            let cx = rng.within(-5.5, 5.5);
            let cy = rng.within(-5.5, 5.5);
            let cz = rng.within(-5.5, 5.5);
            let scale = rng.within(0.9, 2.4);
            let ax = rng.within(-1.0, 1.0);
            let ay = rng.within(-1.0, 1.0);
            let az = rng.within(-1.0, 1.0);
            let len = (ax * ax + ay * ay + az * az).sqrt().max(1e-3);
            let t1 = [ax / len * scale, ay / len * scale, az / len * scale];
            let ref_up = if (ax / len).abs() < 0.7 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
            let cr = [
                t1[1] * ref_up[2] - t1[2] * ref_up[1],
                t1[2] * ref_up[0] - t1[0] * ref_up[2],
                t1[0] * ref_up[1] - t1[1] * ref_up[0],
            ];
            let clen = (cr[0] * cr[0] + cr[1] * cr[1] + cr[2] * cr[2]).sqrt().max(1e-3);
            let scale2 = scale * (0.6 + 0.4 * ((k % 5) as f32 / 4.0));
            let t2 = [cr[0] / clen * scale2, cr[1] / clen * scale2, cr[2] / clen * scale2];
            let v0 = [cx, cy, cz];
            let v1 = [cx + t1[0], cy + t1[1], cz + t1[2]];
            let v2 = [cx + t2[0], cy + t2[1], cz + t2[2]];
            tris.push([v0, v1, v2]);
        }
        tris
    }

    pub fn build_rays(count: usize) -> Vec<Ray> {
        let mut rng = Rng(0x9e37_79b9);
        let tmaxes = [100.0f32, 1000.0, 12.0, 6.5, 3.0, 50.0, 1000.0, 16.0];
        (0..count)
            .map(|k| {
                let (origin, dir) = if k % 2 == 0 {
                    let face = (k / 64) % 6;
                    let u = rng.within(-6.0, 6.0);
                    let v = rng.within(-6.0, 6.0);
                    let origin = match face {
                        0 => [-9.0, u, v],
                        1 => [9.0, u, v],
                        2 => [u, -9.0, v],
                        3 => [u, 9.0, v],
                        4 => [u, v, -9.0],
                        _ => [u, v, 9.0],
                    };
                    let aim = [rng.within(-4.5, 4.5), rng.within(-4.5, 4.5), rng.within(-4.5, 4.5)];
                    let d = [aim[0] - origin[0], aim[1] - origin[1], aim[2] - origin[2]];
                    let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-6);
                    (origin, [d[0] / n, d[1] / n, d[2] / n])
                } else {
                    let origin = [rng.within(-5.5, 5.5), rng.within(-5.5, 5.5), rng.within(-5.5, 5.5)];
                    let mut d = [rng.within(-1.0, 1.0), rng.within(-1.0, 1.0), rng.within(-1.0, 1.0)];
                    if d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < 1e-4 {
                        d = [1.0, 0.25, -0.5];
                    }
                    let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                    (origin, [d[0] / n, d[1] / n, d[2] / n])
                };
                Ray { tmax: tmaxes[k % tmaxes.len()], origin, dir }
            })
            .collect()
    }

    pub fn build_bvh4(tris: &[[[f32; 3]; 3]]) -> ConsoleBvh4 {
        assert!(!tris.is_empty());
        let leaf_bytes = tris.len() * 64;
        let boxes_base = (leaf_bytes + 127) & !127;
        let mut bytes = vec![0u8; boxes_base];
        let mut tri_aabbs = Vec::with_capacity(tris.len());
        let mut tri_centroids = Vec::with_capacity(tris.len());
        for (k, tri) in tris.iter().enumerate() {
            let corners = [tri[0], tri[1], tri[2], [0.0; 3], [0.0; 3]];
            triangles(&mut bytes, k * 64, &corners, TRI_ID_UV);
            let aabb = Aabb::of_tri(tri);
            tri_centroids.push(aabb.centroid());
            tri_aabbs.push(aabb);
        }

        fn split_half<'a>(ids: &'a mut [u32], centroids: &[[f32; 3]]) -> (&'a mut [u32], &'a mut [u32]) {
            let mut bounds = Aabb::empty();
            for &id in ids.iter() {
                bounds.expand_point(centroids[id as usize]);
            }
            let ext = [bounds.max[0] - bounds.min[0], bounds.max[1] - bounds.min[1], bounds.max[2] - bounds.min[2]];
            let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
                0
            } else if ext[1] >= ext[2] {
                1
            } else {
                2
            };
            let mid = ids.len() / 2;
            ids.select_nth_unstable_by(mid, |&a, &b| {
                centroids[a as usize][axis].total_cmp(&centroids[b as usize][axis])
            });
            ids.split_at_mut(mid)
        }

        fn build_node(
            ids: &mut [u32],
            aabbs: &[Aabb],
            centroids: &[[f32; 3]],
            bytes: &mut Vec<u8>,
            internal_nodes: &mut usize,
        ) -> (u32, Aabb, usize) {
            let mut children: [(u32, Aabb); 4] = [(MISS, Aabb { min: [0.0; 3], max: [0.0; 3] }); 4];
            let mut max_child_depth = 0usize;
            if ids.len() <= 4 {
                for (slot, &id) in ids.iter().enumerate() {
                    children[slot] = (id << 3, aabbs[id as usize]);
                }
                max_child_depth = 1;
            } else {
                let (left, right) = split_half(ids, centroids);
                let mut groups: Vec<&mut [u32]> = Vec::with_capacity(4);
                for half in [left, right] {
                    if half.len() >= 2 {
                        let (a, b) = split_half(half, centroids);
                        groups.push(a);
                        groups.push(b);
                    } else {
                        groups.push(half);
                    }
                }
                for (slot, group) in groups.into_iter().enumerate() {
                    if group.len() == 1 {
                        let id = group[0];
                        children[slot] = (id << 3, aabbs[id as usize]);
                        max_child_depth = max_child_depth.max(1);
                    } else {
                        let (ptr, aabb, depth) = build_node(group, aabbs, centroids, bytes, internal_nodes);
                        children[slot] = (ptr, aabb);
                        max_child_depth = max_child_depth.max(depth);
                    }
                }
            }
            let at = bytes.len();
            assert_eq!(at % 128, 0);
            bytes.resize(at + 128, 0);
            let mut total = Aabb::empty();
            let packed: Boxes = std::array::from_fn(|i| {
                let (ptr, aabb) = children[i];
                if ptr != MISS {
                    total.expand(&aabb);
                }
                (ptr, aabb.min, aabb.max)
            });
            box32(bytes, at, &packed);
            *internal_nodes += 1;
            (((at >> 3) as u32) | 5, total, max_child_depth + 1)
        }

        let mut ids: Vec<u32> = (0..tris.len() as u32).collect();
        let mut internal_nodes = 0usize;
        let (root_ptr, _, max_depth) = build_node(&mut ids, &tri_aabbs, &tri_centroids, &mut bytes, &mut internal_nodes);
        assert!(3 * max_depth + 2 <= STACK_SLOTS, "BVH4 depth {max_depth} exceeds LDS stack capacity {STACK_SLOTS}");
        ConsoleBvh4 { bytes, root_ptr, internal_nodes, max_depth }
    }

    /// 64-byte ray record shared by both the GFX10 walk (`[ox,oy,oz,tmax, dx,dy,dz,0, ix,iy,iz,0, 0,0,0,0]`)
    /// and the `VK_KHR_ray_query` shader (which reads words 0..7 and ignores `inv_dir`).
    pub fn pack_rays(rays: &[Ray]) -> Vec<u32> {
        let mut out = vec![0u32; rays.len() * 16];
        for (k, ray) in rays.iter().enumerate() {
            let inv = ray.dir.map(|x| 1.0 / x);
            let dst = &mut out[k * 16..k * 16 + 16];
            dst[0] = ray.origin[0].to_bits();
            dst[1] = ray.origin[1].to_bits();
            dst[2] = ray.origin[2].to_bits();
            dst[3] = ray.tmax.to_bits();
            dst[4] = ray.dir[0].to_bits();
            dst[5] = ray.dir[1].to_bits();
            dst[6] = ray.dir[2].to_bits();
            dst[8] = inv[0].to_bits();
            dst[9] = inv[1].to_bits();
            dst[10] = inv[2].to_bits();
        }
        out
    }

    pub fn walk_push(bvh: &ConsoleBvh4, ray_count: u32) -> [u32; 64] {
        let mut push = [0u32; 64];
        push[0] = WALK_RAYS as u32;
        push[1] = (WALK_RAYS >> 32) as u32;
        push[2] = WALK_OUT as u32;
        push[3] = (WALK_OUT >> 32) as u32;
        push[4] = bvh.root_ptr;
        push[5] = (WALK_NODES >> 35) as u32;
        push[6] = ray_count;
        push[8..12].copy_from_slice(&TITLE);
        push
    }

    struct Asm {
        words: Vec<u32>,
        labels: Vec<Option<usize>>,
        fixups: Vec<(usize, usize)>,
    }

    impl Asm {
        fn new() -> Self {
            Self { words: Vec::new(), labels: Vec::new(), fixups: Vec::new() }
        }

        fn label(&mut self) -> usize {
            let id = self.labels.len();
            self.labels.push(None);
            id
        }

        fn bind(&mut self, label: usize) {
            assert!(self.labels[label].is_none());
            self.labels[label] = Some(self.words.len());
        }

        fn raw(&mut self, words: &[u32]) {
            self.words.extend_from_slice(words);
        }

        fn op(&mut self, name: &str, dst: Option<Arg>, src: &[Arg]) {
            let encoded = assemble(name, dst, src, Mods::default())
                .unwrap_or_else(|| panic!("failed to assemble {name} {dst:?} {src:?}"));
            self.words.extend(encoded);
        }

        fn branch(&mut self, sopp_hi: u32, label: usize) {
            let at = self.words.len();
            self.words.push(sopp_hi);
            self.fixups.push((at, label));
        }

        fn finish(mut self) -> Vec<u8> {
            for (at, label) in self.fixups {
                let target = self.labels[label].expect("unbound label");
                let rel = (target as isize) - (at as isize + 1);
                let imm = i16::try_from(rel).expect("branch offset fits in simm16") as u16;
                self.words[at] |= u32::from(imm);
            }
            self.words.push(END);
            self.words.into_iter().flat_map(u32::to_le_bytes).collect()
        }
    }

    const S_BRANCH: u32 = 0xBF82_0000;
    const S_CBRANCH_EXECZ: u32 = 0xBF88_0000;
    const EXEC: u8 = 126;
    const VCC: u8 = 106;

    pub fn walk_code() -> Vec<u8> {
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

        // v25 = lane << 2 (base LDS byte slot for this lane); v2 = global_id = (s14 << 6) + v0
        a.op("v_lshlrev_b32", Some(Arg::V(25)), &[Arg::Code(128 + 2), Arg::V(0)]);
        a.op("v_lshl_add_u32", Some(Arg::V(2)), &[Arg::S(14), Arg::Code(128 + 6), Arg::V(0)]);
        a.op("v_cmp_lt_u32", None, &[Arg::V(2), Arg::S(6)]);
        a.op("s_and_b64", Some(Arg::S(EXEC)), &[Arg::S(EXEC), Arg::S(VCC)]);
        a.branch(S_CBRANCH_EXECZ, l_exit);
        a.op("s_mov_b64", Some(Arg::S(16)), &[Arg::S(EXEC)]);

        // global_load_dwordx4 v[7:10], v1, s[0:1] offset:0  -> v7=ox, v8=oy, v9=oz, v10=tmax
        a.op("v_lshlrev_b32", Some(Arg::V(1)), &[Arg::Code(128 + 6), Arg::V(2)]);
        a.raw(&[0xdc38_8000, (16 << 24) | 1]); // v16..19 = [ox, oy, oz, tmax]
        a.op("v_mov_b32", Some(Arg::V(7)), &[Arg::V(16)]);
        a.op("v_mov_b32", Some(Arg::V(8)), &[Arg::V(17)]);
        a.op("v_mov_b32", Some(Arg::V(9)), &[Arg::V(18)]);
        a.op("v_mov_b32", Some(Arg::V(6)), &[Arg::V(19)]);
        a.raw(&[0xdc38_8000 | 16, (10 << 24) | 1]); // v10..13 = [dx, dy, dz, 0]
        a.raw(&[0xdc38_8000 | 32, (13 << 24) | 1]); // v13..16 = [ix, iy, iz, 0]

        a.op("v_mov_b32", Some(Arg::V(26)), &[Arg::Lit(MISS)]);
        a.op("v_mov_b32", Some(Arg::V(30)), &[Arg::Lit(256)]);
        a.op("v_mov_b32", Some(Arg::V(31)), &[Arg::Code(128)]);

        a.op("v_mov_b32", Some(Arg::V(20)), &[Arg::V(26)]);
        a.op("v_mov_b32", Some(Arg::V(21)), &[Arg::V(6)]);
        a.op("v_mov_b32", Some(Arg::V(22)), &[Arg::V(31)]);
        a.op("v_mov_b32", Some(Arg::V(23)), &[Arg::V(31)]);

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

        a.op("v_and_b32", Some(Arg::V(27)), &[Arg::Code(128 + 7), Arg::V(4)]);
        a.op("v_cmp_eq_u32", Some(Arg::S(18)), &[Arg::Code(128 + 5), Arg::V(27)]);

        a.op("s_and_saveexec_b64", Some(Arg::S(20)), &[Arg::S(18)]);
        a.branch(S_CBRANCH_EXECZ, l_not_box);
        for (child_reg, skip_lbl) in [(19u8, l_skip3), (18u8, l_skip2), (17u8, l_skip1)] {
            a.op("v_cmp_ne_u32", None, &[Arg::V(child_reg), Arg::V(26)]);
            a.op("s_and_saveexec_b64", Some(Arg::S(22)), &[Arg::S(VCC)]);
            a.branch(S_CBRANCH_EXECZ, skip_lbl);
            a.raw(&[0xd834_0000, (u32::from(child_reg) << 8) | 24]); // ds_write_b32 v24, v_child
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
        a.op("v_cmp_ge_f32", Some(Arg::S(22)), &[Arg::V(29), Arg::V(31)]);
        a.op("v_cmp_lt_f32", None, &[Arg::V(29), Arg::V(6)]);
        a.op("s_and_b64", Some(Arg::S(VCC)), &[Arg::S(VCC), Arg::S(22)]);
        a.op("s_and_saveexec_b64", Some(Arg::S(22)), &[Arg::S(VCC)]);
        a.branch(S_CBRANCH_EXECZ, l_skip_hit);
        a.op("v_mov_b32", Some(Arg::V(6)), &[Arg::V(29)]);
        a.op("v_lshrrev_b32", Some(Arg::V(20)), &[Arg::Code(128 + 3), Arg::V(4)]);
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
        a.raw(&[0xdc78_8000, (2 << 16) | (20 << 8) | 1]); // global_store_dwordx4 v1, v[20:23], s[2:3]

        a.bind(l_exit);
        a.finish()
    }

    pub fn ray_query_spirv() -> Vec<u32> {
        let mut w = vec![0x0723_0203, 0x0001_0500, 0, 84, 0];
        let mut op = |code: u32, args: &[u32]| {
            w.push((((args.len() + 1) as u32) << 16) | code);
            w.extend_from_slice(args);
        };
        let str_words = |s: &str| -> Vec<u32> {
            let mut b = s.as_bytes().to_vec();
            b.push(0);
            while !b.len().is_multiple_of(4) {
                b.push(0);
            }
            b.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect()
        };

        op(17, &[1]); // OpCapability Shader
        op(17, &[4472]); // OpCapability RayQueryKHR
        op(10, &str_words("SPV_KHR_ray_query")); // OpExtension
        op(14, &[0, 1]); // OpMemoryModel Logical GLSL450

        let mut ep = vec![5, 40];
        ep.extend(str_words("main"));
        ep.extend([13, 25, 21, 29]);
        op(15, &ep);
        op(16, &[40, 17, 64, 1, 1]); // OpExecutionMode LocalSize 64 1 1

        op(71, &[13, 11, 28]); // %gl_gid BuiltIn GlobalInvocationId
        op(72, &[17, 0, 35, 0]); // RayRec.a Offset 0
        op(72, &[17, 1, 35, 16]); // RayRec.b Offset 16
        op(72, &[17, 2, 35, 32]); // RayRec.c Offset 32
        op(72, &[17, 3, 35, 48]); // RayRec.d Offset 48
        op(71, &[18, 6, 64]); // RuntimeArray<RayRec> ArrayStride 64
        op(71, &[19, 2]); // RaysBlock Block
        op(72, &[19, 0, 35, 0]); // RaysBlock.rays Offset 0
        op(72, &[19, 0, 24]); // RaysBlock.rays NonWritable
        op(71, &[21, 24]); // %rays NonWritable
        op(71, &[21, 34, 0]); // %rays DescriptorSet 0
        op(71, &[21, 33, 1]); // %rays Binding 1
        op(71, &[25, 34, 0]); // %tlas DescriptorSet 0
        op(71, &[25, 33, 0]); // %tlas Binding 0
        op(71, &[26, 6, 16]); // RuntimeArray<uvec4> ArrayStride 16
        op(71, &[27, 2]); // OutBlock Block
        op(72, &[27, 0, 35, 0]); // OutBlock.out Offset 0
        op(72, &[27, 0, 25]); // OutBlock.out NonReadable
        op(71, &[29, 25]); // %out NonReadable
        op(71, &[29, 34, 0]); // %out DescriptorSet 0
        op(71, &[29, 33, 2]); // %out Binding 2

        op(19, &[1]); // %1 = void
        op(33, &[2, 1]); // %2 = fn() -> void
        op(20, &[3]); // %3 = bool
        op(21, &[4, 32, 0]); // %4 = u32
        op(21, &[5, 32, 1]); // %5 = i32
        op(22, &[6, 32]); // %6 = f32
        op(23, &[7, 6, 2]); // %7 = vec2<f32>
        op(23, &[8, 6, 3]); // %8 = vec3<f32>
        op(23, &[9, 4, 3]); // %9 = uvec3
        op(23, &[10, 4, 4]); // %10 = uvec4

        op(32, &[11, 1, 9]); // %11 = ptr Input uvec3
        op(32, &[12, 1, 4]); // %12 = ptr Input u32
        op(59, &[11, 13, 1]); // %13 = var Input uvec3

        op(30, &[17, 10, 10, 10, 10]); // %17 = RayRec
        op(29, &[18, 17]); // %18 = RuntimeArray<RayRec>
        op(30, &[19, 18]); // %19 = RaysBlock
        op(32, &[20, 12, 19]); // %20 = ptr StorageBuffer RaysBlock
        op(59, &[20, 21, 12]); // %21 = var StorageBuffer RaysBlock
        op(32, &[22, 12, 10]); // %22 = ptr StorageBuffer uvec4

        op(5341, &[23]); // %23 = OpTypeAccelerationStructureKHR
        op(32, &[24, 0, 23]); // %24 = ptr UniformConstant AS
        op(59, &[24, 25, 0]); // %25 = var UniformConstant AS

        op(29, &[26, 10]); // %26 = RuntimeArray<uvec4>
        op(30, &[27, 26]); // %27 = OutBlock
        op(32, &[28, 12, 27]); // %28 = ptr StorageBuffer OutBlock
        op(59, &[28, 29, 12]); // %29 = var StorageBuffer OutBlock

        op(4472, &[30]); // %30 = OpTypeRayQueryKHR
        op(32, &[31, 7, 30]); // %31 = ptr Function RayQueryKHR

        op(43, &[4, 32, 0]); // %32 = u32 0
        op(43, &[4, 33, 1]); // %33 = u32 1 (RayFlagsOpaqueKHR, CommittedTriangle)
        op(43, &[4, 34, 0xFF]); // %34 = u32 0xFF (cull mask)
        op(43, &[4, 35, MISS]); // %35 = u32 0xFFFF_FFFF
        op(43, &[5, 36, 0]); // %36 = i32 0
        op(43, &[5, 37, 1]); // %37 = i32 1 (Committed intersection scope)
        op(43, &[6, 38, 0]); // %38 = f32 0.0 (tmin)

        op(54, &[1, 40, 0, 2]);
        op(248, &[41]); // %41 = entry label
        op(59, &[31, 42, 7]); // %42 = var Function RayQueryKHR

        op(65, &[12, 43, 13, 32]); // %43 = &gl_gid.x
        op(61, &[4, 44, 43]); // %44 = gid
        op(68, &[4, 45, 21, 0]); // %45 = OpArrayLength %rays 0
        op(174, &[3, 46, 44, 45]); // %46 = gid >= len
        op(247, &[48, 0]); // OpSelectionMerge %48 None
        op(250, &[46, 47, 48]); // OpBranchConditional %46 %47 %48
        op(248, &[47]); // %47 = early return
        op(253, &[]); // OpReturn

        op(248, &[48]); // %48 = in-bounds
        op(65, &[22, 49, 21, 36, 44, 36]); // &rays[gid].a
        op(61, &[10, 50, 49]); // %50 = a (uvec4)
        op(65, &[22, 51, 21, 36, 44, 37]); // &rays[gid].b
        op(61, &[10, 52, 51]); // %52 = b (uvec4)

        op(79, &[9, 53, 50, 50, 0, 1, 2]); // %53 = a.xyz (uvec3)
        op(124, &[8, 54, 53]); // %54 = origin (vec3)
        op(81, &[4, 55, 50, 3]); // %55 = a.w (tmax_bits)
        op(124, &[6, 56, 55]); // %56 = tmax (f32)
        op(79, &[9, 57, 52, 52, 0, 1, 2]); // %57 = b.xyz (uvec3)
        op(124, &[8, 58, 57]); // %58 = dir (vec3)

        op(61, &[23, 59, 25]); // %59 = load tlas
        op(4473, &[42, 59, 33, 34, 54, 38, 58, 56]);
        op(249, &[60]); // OpBranch %60 (loop header)

        op(248, &[60]); // %60 = loop header
        op(246, &[63, 62, 0]); // OpLoopMerge %63 %62 None
        op(249, &[61]); // OpBranch %61
        op(248, &[61]); // %61 = body
        op(4477, &[3, 64, 42]); // %64 = OpRayQueryProceedKHR %rq
        op(250, &[64, 62, 63]); // if proceed -> continue(%62), else merge(%63)
        op(248, &[62]); // %62 = continue
        op(249, &[60]); // OpBranch %60

        op(248, &[63]); // %63 = after loop
        op(80, &[10, 65, 35, 55, 32, 32]); // %65 = miss result
        op(4479, &[4, 66, 42, 37]); // %66 = OpRayQueryGetIntersectionTypeKHR %rq Committed
        op(170, &[3, 67, 66, 33]); // %67 = hitType == 1 (CommittedTriangle)
        op(247, &[69, 0]); // OpSelectionMerge %69 None
        op(250, &[67, 68, 69]); // if hit -> %68, else %69

        op(248, &[68]); // %68 = hit block
        op(6023, &[4, 70, 42, 37]); // %70 = prim_id (u32)
        op(6018, &[6, 71, 42, 37]); // %71 = t (f32)
        op(124, &[4, 72, 71]); // %72 = t_bits
        op(6024, &[7, 73, 42, 37]); // %73 = bary (vec2)
        op(81, &[6, 74, 73, 0]); // %74 = bary.x
        op(124, &[4, 75, 74]); // %75 = u_bits
        op(81, &[6, 76, 73, 1]); // %76 = bary.y
        op(124, &[4, 77, 76]); // %77 = v_bits
        op(80, &[10, 78, 70, 72, 75, 77]); // %78 = hit uvec4
        op(249, &[69]); // OpBranch %69

        op(248, &[69]); // %69 = merge
        op(245, &[10, 79, 65, 63, 78, 68]); // %79 = OpPhi (%65 from %63, %78 from %68)
        op(65, &[22, 80, 29, 36, 44]); // %80 = &out[gid]
        op(62, &[80, 79]); // OpStore %80 %79
        op(253, &[]); // OpReturn
        op(56, &[]); // OpFunctionEnd
        w
    }

    #[cfg(test)]
    pub fn brute_force(tris: &[[[f32; 3]; 3]], ray: &Ray) -> [u32; 4] {
        let mut best_prim = MISS;
        let mut best_t = ray.tmax;
        let mut best_u = 0.0f32;
        let mut best_v = 0.0f32;
        for (idx, &[v0, v1, v2]) in tris.iter().enumerate() {
            let e1 = [v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]];
            let e2 = [v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]];
            let p = [
                ray.dir[1] * e2[2] - ray.dir[2] * e2[1],
                ray.dir[2] * e2[0] - ray.dir[0] * e2[2],
                ray.dir[0] * e2[1] - ray.dir[1] * e2[0],
            ];
            let det = e1[0] * p[0] + e1[1] * p[1] + e1[2] * p[2];
            if det.abs() < 1e-12 {
                continue;
            }
            let inv_det = 1.0 / det;
            let s = [ray.origin[0] - v0[0], ray.origin[1] - v0[1], ray.origin[2] - v0[2]];
            let u = (s[0] * p[0] + s[1] * p[1] + s[2] * p[2]) * inv_det;
            if !(0.0..=1.0).contains(&u) {
                continue;
            }
            let q = [s[1] * e1[2] - s[2] * e1[1], s[2] * e1[0] - s[0] * e1[2], s[0] * e1[1] - s[1] * e1[0]];
            let v = (ray.dir[0] * q[0] + ray.dir[1] * q[1] + ray.dir[2] * q[2]) * inv_det;
            if v < 0.0 || u + v > 1.0 {
                continue;
            }
            let t = (e2[0] * q[0] + e2[1] * q[1] + e2[2] * q[2]) * inv_det;
            if t >= 0.0 && t < best_t {
                best_prim = idx as u32;
                best_t = t;
                best_u = u;
                best_v = v;
            }
        }
        [best_prim, best_t.to_bits(), best_u.to_bits(), best_v.to_bits()]
    }

    pub fn run_interpreter(
        program: &Program,
        bvh: &ConsoleBvh4,
        rays: &[Ray],
    ) -> Result<(Vec<[u32; 4]>, f64), String> {
        let round_page = |n: usize| (n.max(1) + PAGE - 1) & !(PAGE - 1);
        let mut nodes_bytes = bvh.bytes.clone();
        nodes_bytes.resize(round_page(nodes_bytes.len()), 0);
        let packed = pack_rays(rays);
        let mut ray_bytes: Vec<u8> = packed.iter().flat_map(|w| w.to_le_bytes()).collect();
        ray_bytes.resize(round_page(ray_bytes.len()), 0);
        let out_bytes = round_page(rays.len() * 16);
        let push = walk_push(bvh, rays.len() as u32);
        let groups = [rays.len().div_ceil(64) as u32, 1, 1];

        let started = Instant::now();
        let mut shadow = Shadow::new(|addr, dst: &mut [u8]| {
            if addr >= WALK_NODES && addr + dst.len() as u64 <= WALK_NODES + nodes_bytes.len() as u64 {
                let off = (addr - WALK_NODES) as usize;
                dst.copy_from_slice(&nodes_bytes[off..off + dst.len()]);
                true
            } else if addr >= WALK_RAYS && addr + dst.len() as u64 <= WALK_RAYS + ray_bytes.len() as u64 {
                let off = (addr - WALK_RAYS) as usize;
                dst.copy_from_slice(&ray_bytes[off..off + dst.len()]);
                true
            } else if addr >= WALK_OUT && addr + dst.len() as u64 <= WALK_OUT + out_bytes as u64 {
                dst.fill(0);
                true
            } else {
                false
            }
        });
        let ran = dispatch::Dispatch::new(program, &WALK_IO, &push).run(groups, &mut shadow, 1 << 20);
        let elapsed_ns = started.elapsed().as_secs_f64() * 1e9;
        if let Some(stuck) = &ran.stuck {
            return Err(format!("interpreter trapped: {}", stuck.trap));
        }
        if ran.late {
            return Err("interpreter hit instruction limit".into());
        }
        let mut results = Vec::with_capacity(rays.len());
        for k in 0..rays.len() {
            let addr = WALK_OUT + (k as u64) * 16;
            let page = addr & !(PAGE as u64 - 1);
            let off = (addr - page) as usize;
            let written = shadow.written.get(&page).ok_or_else(|| format!("missing output page for ray {k}"))?;
            let words: [u32; 4] = std::array::from_fn(|w| {
                u32::from_le_bytes(written.bytes[off + 4 * w..off + 4 * w + 4].try_into().unwrap())
            });
            results.push(words);
        }
        Ok((results, elapsed_ns / rays.len() as f64))
    }

    pub struct DiffSummary {
        pub total: usize,
        pub hits_a: usize,
        pub hits_b: usize,
        pub hit_miss_agree: usize,
        pub prim_agree: usize,
        pub shared_hits: usize,
        pub close_agree: usize,
        pub exact_bits: usize,
        pub max_dt: f32,
        pub max_duv: f32,
        pub examples: Vec<String>,
    }

    pub fn diff_results(
        name_a: &str,
        a: &[[u32; 4]],
        name_b: &str,
        b: &[[u32; 4]],
        rays: &[Ray],
        every: bool,
    ) -> DiffSummary {
        assert_eq!(a.len(), b.len());
        let mut s = DiffSummary {
            total: a.len(),
            hits_a: 0,
            hits_b: 0,
            hit_miss_agree: 0,
            prim_agree: 0,
            shared_hits: 0,
            close_agree: 0,
            exact_bits: 0,
            max_dt: 0.0,
            max_duv: 0.0,
            examples: Vec::new(),
        };
        let fmt_hit = |w: [u32; 4]| -> String {
            if w[0] == MISS {
                format!("miss (tmax={:.4}, raw={w:08x?})", f32::from_bits(w[1]))
            } else {
                format!(
                    "hit prim={} t={:.6} uv=({:.5}, {:.5}) raw={w:08x?}",
                    w[0],
                    f32::from_bits(w[1]),
                    f32::from_bits(w[2]),
                    f32::from_bits(w[3])
                )
            }
        };
        for k in 0..a.len() {
            let (wa, wb) = (a[k], b[k]);
            let ha = wa[0] != MISS;
            let hb = wb[0] != MISS;
            s.hits_a += usize::from(ha);
            s.hits_b += usize::from(hb);
            let verdict_same = ha == hb;
            s.hit_miss_agree += usize::from(verdict_same);
            let bits_same = wa == wb;
            s.exact_bits += usize::from(bits_same);
            let close = match (ha, hb) {
                (false, false) => true,
                (true, true) => {
                    s.shared_hits += 1;
                    let prim_same = wa[0] == wb[0];
                    s.prim_agree += usize::from(prim_same);
                    let (ta, tb) = (f32::from_bits(wa[1]), f32::from_bits(wb[1]));
                    let (ua, ub) = (f32::from_bits(wa[2]), f32::from_bits(wb[2]));
                    let (va, vb) = (f32::from_bits(wa[3]), f32::from_bits(wb[3]));
                    if prim_same {
                        s.max_dt = s.max_dt.max((ta - tb).abs());
                        s.max_duv = s.max_duv.max((ua - ub).abs()).max((va - vb).abs());
                    }
                    prim_same && near(ta, tb) && near(ua, ub) && near(va, vb)
                }
                _ => false,
            };
            s.close_agree += usize::from(close);
            if every || (!close && s.examples.len() < 5) {
                let r = &rays[k];
                s.examples.push(format!(
                    "  ray {k}: tmax={} origin={:?} dir={:?}\n    {name_a}: {}\n    {name_b}: {}",
                    r.tmax,
                    r.origin,
                    r.dir,
                    fmt_hit(wa),
                    fmt_hit(wb),
                ));
            }
        }
        s
    }

    fn print_diff(label: &str, d: &DiffSummary) {
        let miss_disagree = d.total - d.hit_miss_agree;
        let close_disagree = d.total - d.close_agree;
        println!(
            "{label}: {}/{} hit/miss agree ({miss_disagree} differ; hits {} vs {}), {}/{} shared-hit prim agree, {}/{} close to 1e-4 ({close_disagree} differ, max |dt|={:.2e}, max |duv|={:.2e}), {}/{} exact bits",
            d.hit_miss_agree,
            d.total,
            d.hits_a,
            d.hits_b,
            d.prim_agree,
            d.shared_hits,
            d.close_agree,
            d.total,
            d.max_dt,
            d.max_duv,
            d.exact_bits,
            d.total,
        );
        for line in &d.examples {
            println!("{line}");
        }
    }

    struct TimingStats {
        min_ns_per_ray: f64,
        median_ns_per_ray: f64,
        mean_ns_per_ray: f64,
        median_ms: f64,
    }

    fn summarize_timing(mut samples_ns: Vec<f64>, rays: usize) -> TimingStats {
        samples_ns.sort_by(f64::total_cmp);
        let n = samples_ns.len();
        let min = samples_ns[0];
        let median = if n % 2 == 1 { samples_ns[n / 2] } else { 0.5 * (samples_ns[n / 2 - 1] + samples_ns[n / 2]) };
        let mean = samples_ns.iter().sum::<f64>() / n as f64;
        let r = rays as f64;
        TimingStats {
            min_ns_per_ray: min / r,
            median_ns_per_ray: median / r,
            mean_ns_per_ray: mean / r,
            median_ms: median / 1e6,
        }
    }

    struct HostAccel {
        blas: VkAccelerationStructureKHR,
        blas_buf: VkBufferAlloc,
        tlas: VkAccelerationStructureKHR,
        tlas_buf: VkBufferAlloc,
        vertex_buf: VkBufferAlloc,
        instance_buf: VkBufferAlloc,
    }

    impl HostAccel {
        fn build(ctx: &VkContext, tris: &[[[f32; 3]; 3]]) -> Result<Self, VkError> {
            let create_as = ctx
                .dev
                .create_acceleration_structure_khr
                .ok_or_else(|| VkError::Unsupported("vkCreateAccelerationStructureKHR".into()))?;
            let get_sizes = ctx
                .dev
                .get_acceleration_structure_build_sizes_khr
                .ok_or_else(|| VkError::Unsupported("vkGetAccelerationStructureBuildSizesKHR".into()))?;
            let get_addr = ctx
                .dev
                .get_acceleration_structure_device_address_khr
                .ok_or_else(|| VkError::Unsupported("vkGetAccelerationStructureDeviceAddressKHR".into()))?;
            let cmd_build = ctx
                .dev
                .cmd_build_acceleration_structures_khr
                .ok_or_else(|| VkError::Unsupported("vkCmdBuildAccelerationStructuresKHR".into()))?;

            let scratch_align = u64::from(ctx.acceleration_structure_props.minAccelerationStructureScratchOffsetAlignment).max(256);
            let align_up = |addr: u64, align: u64| (addr + align - 1) & !(align - 1);

            let vertex_bytes = (tris.len() * 3 * 12) as u64;
            let vertex_buf = ctx.create_buffer(
                vertex_bytes.max(64),
                VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_BIT_KHR,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                true,
            )?;
            let mut verts = Vec::with_capacity(tris.len() * 9);
            for tri in tris {
                for p in tri {
                    verts.extend_from_slice(p);
                }
            }
            unsafe {
                std::ptr::copy_nonoverlapping(verts.as_ptr().cast::<u8>(), vertex_buf.mapped, vertex_bytes as usize);
            }

            let blas_geom = VkAccelerationStructureGeometryKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR,
                pNext: std::ptr::null(),
                geometryType: VK_GEOMETRY_TYPE_TRIANGLES_KHR,
                geometry: VkAccelerationStructureGeometryDataKHR {
                    triangles: VkAccelerationStructureGeometryTrianglesDataKHR {
                        sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_TRIANGLES_DATA_KHR,
                        pNext: std::ptr::null(),
                        vertexFormat: VK_FORMAT_R32G32B32_SFLOAT,
                        vertexData: VkDeviceOrHostAddressConstKHR { deviceAddress: vertex_buf.device_address },
                        vertexStride: 12,
                        maxVertex: (tris.len() * 3 - 1) as u32,
                        indexType: VK_INDEX_TYPE_NONE_KHR,
                        indexData: VkDeviceOrHostAddressConstKHR { deviceAddress: 0 },
                        transformData: VkDeviceOrHostAddressConstKHR { deviceAddress: 0 },
                    },
                },
                flags: VK_GEOMETRY_OPAQUE_BIT_KHR,
            };
            let mut blas_build = VkAccelerationStructureBuildGeometryInfoKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR,
                pNext: std::ptr::null(),
                r#type: VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR,
                flags: VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_TRACE_BIT_KHR,
                mode: VK_BUILD_ACCELERATION_STRUCTURE_MODE_BUILD_KHR,
                srcAccelerationStructure: VK_NULL_HANDLE,
                dstAccelerationStructure: VK_NULL_HANDLE,
                geometryCount: 1,
                pGeometries: &blas_geom,
                ppGeometries: std::ptr::null(),
                scratchData: VkDeviceOrHostAddressKHR { deviceAddress: 0 },
            };
            let prim_count = tris.len() as u32;
            let mut blas_sizes = VkAccelerationStructureBuildSizesInfoKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_SIZES_INFO_KHR,
                pNext: std::ptr::null_mut(),
                accelerationStructureSize: 0,
                updateScratchSize: 0,
                buildScratchSize: 0,
            };
            unsafe {
                get_sizes(
                    ctx.device,
                    VK_ACCELERATION_STRUCTURE_BUILD_TYPE_DEVICE_KHR,
                    &blas_build,
                    &prim_count,
                    &mut blas_sizes,
                );
            }
            let blas_buf = ctx.create_buffer(
                blas_sizes.accelerationStructureSize.max(256),
                VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_STORAGE_BIT_KHR,
                VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                true,
            )?;
            let blas_create = VkAccelerationStructureCreateInfoKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_CREATE_INFO_KHR,
                pNext: std::ptr::null(),
                createFlags: 0,
                buffer: blas_buf.buffer,
                offset: 0,
                size: blas_sizes.accelerationStructureSize,
                r#type: VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR,
                deviceAddress: 0,
            };
            let mut blas = VK_NULL_HANDLE;
            VkError::check("vkCreateAccelerationStructureKHR(BLAS)", unsafe {
                create_as(ctx.device, &blas_create, std::ptr::null(), &mut blas)
            })?;
            let blas_scratch = ctx.create_buffer(
                blas_sizes.buildScratchSize.max(256) + scratch_align,
                VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
                VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                true,
            )?;
            blas_build.dstAccelerationStructure = blas;
            blas_build.scratchData = VkDeviceOrHostAddressKHR {
                deviceAddress: align_up(blas_scratch.device_address, scratch_align),
            };
            let blas_range = VkAccelerationStructureBuildRangeInfoKHR {
                primitiveCount: prim_count,
                primitiveOffset: 0,
                firstVertex: 0,
                transformOffset: 0,
            };
            let blas_range_ptr: *const VkAccelerationStructureBuildRangeInfoKHR = &blas_range;
            let blas_res = ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
                unsafe { cmd_build(cmd, 1, &blas_build, &blas_range_ptr) };
                Ok(())
            });
            ctx.destroy_buffer_alloc(blas_scratch);
            blas_res?;

            let blas_addr = unsafe {
                get_addr(
                    ctx.device,
                    &VkAccelerationStructureDeviceAddressInfoKHR {
                        sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_DEVICE_ADDRESS_INFO_KHR,
                        pNext: std::ptr::null(),
                        accelerationStructure: blas,
                    },
                )
            };

            let instance_buf = ctx.create_buffer(
                size_of::<VkAccelerationStructureInstanceKHR>() as u64,
                VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_BIT_KHR,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                true,
            )?;
            let inst = VkAccelerationStructureInstanceKHR {
                transform: VkTransformMatrixKHR {
                    matrix: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
                },
                instanceCustomIndexAndMask: 0xFF << 24,
                instanceShaderBindingTableRecordOffsetAndFlags: 0,
                accelerationStructureReference: blas_addr,
            };
            unsafe {
                std::ptr::write(instance_buf.mapped.cast::<VkAccelerationStructureInstanceKHR>(), inst);
            }
            let tlas_geom = VkAccelerationStructureGeometryKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR,
                pNext: std::ptr::null(),
                geometryType: VK_GEOMETRY_TYPE_INSTANCES_KHR,
                geometry: VkAccelerationStructureGeometryDataKHR {
                    instances: VkAccelerationStructureGeometryInstancesDataKHR {
                        sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_INSTANCES_DATA_KHR,
                        pNext: std::ptr::null(),
                        arrayOfPointers: VK_FALSE,
                        data: VkDeviceOrHostAddressConstKHR { deviceAddress: instance_buf.device_address },
                    },
                },
                flags: VK_GEOMETRY_OPAQUE_BIT_KHR,
            };
            let mut tlas_build = VkAccelerationStructureBuildGeometryInfoKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR,
                pNext: std::ptr::null(),
                r#type: VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR,
                flags: VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_TRACE_BIT_KHR,
                mode: VK_BUILD_ACCELERATION_STRUCTURE_MODE_BUILD_KHR,
                srcAccelerationStructure: VK_NULL_HANDLE,
                dstAccelerationStructure: VK_NULL_HANDLE,
                geometryCount: 1,
                pGeometries: &tlas_geom,
                ppGeometries: std::ptr::null(),
                scratchData: VkDeviceOrHostAddressKHR { deviceAddress: 0 },
            };
            let inst_count = 1u32;
            let mut tlas_sizes = VkAccelerationStructureBuildSizesInfoKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_SIZES_INFO_KHR,
                pNext: std::ptr::null_mut(),
                accelerationStructureSize: 0,
                updateScratchSize: 0,
                buildScratchSize: 0,
            };
            unsafe {
                get_sizes(
                    ctx.device,
                    VK_ACCELERATION_STRUCTURE_BUILD_TYPE_DEVICE_KHR,
                    &tlas_build,
                    &inst_count,
                    &mut tlas_sizes,
                );
            }
            let tlas_buf = ctx.create_buffer(
                tlas_sizes.accelerationStructureSize.max(256),
                VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_STORAGE_BIT_KHR,
                VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                true,
            )?;
            let tlas_create = VkAccelerationStructureCreateInfoKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_CREATE_INFO_KHR,
                pNext: std::ptr::null(),
                createFlags: 0,
                buffer: tlas_buf.buffer,
                offset: 0,
                size: tlas_sizes.accelerationStructureSize,
                r#type: VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR,
                deviceAddress: 0,
            };
            let mut tlas = VK_NULL_HANDLE;
            VkError::check("vkCreateAccelerationStructureKHR(TLAS)", unsafe {
                create_as(ctx.device, &tlas_create, std::ptr::null(), &mut tlas)
            })?;
            let tlas_scratch = ctx.create_buffer(
                tlas_sizes.buildScratchSize.max(256) + scratch_align,
                VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
                VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                true,
            )?;
            tlas_build.dstAccelerationStructure = tlas;
            tlas_build.scratchData = VkDeviceOrHostAddressKHR {
                deviceAddress: align_up(tlas_scratch.device_address, scratch_align),
            };
            let tlas_range = VkAccelerationStructureBuildRangeInfoKHR {
                primitiveCount: 1,
                primitiveOffset: 0,
                firstVertex: 0,
                transformOffset: 0,
            };
            let tlas_range_ptr: *const VkAccelerationStructureBuildRangeInfoKHR = &tlas_range;
            let barrier = VkMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                pNext: std::ptr::null(),
                srcStageMask: VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR,
                srcAccessMask: VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR,
                dstStageMask: VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                dstAccessMask: VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR,
            };
            let dep = VkDependencyInfo {
                sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                pNext: std::ptr::null(),
                dependencyFlags: 0,
                memoryBarrierCount: 1,
                pMemoryBarriers: &barrier,
                bufferMemoryBarrierCount: 0,
                pBufferMemoryBarriers: std::ptr::null(),
                imageMemoryBarrierCount: 0,
                pImageMemoryBarriers: std::ptr::null(),
            };
            let tlas_res = ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
                unsafe {
                    cmd_build(cmd, 1, &tlas_build, &tlas_range_ptr);
                    (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
                }
                Ok(())
            });
            ctx.destroy_buffer_alloc(tlas_scratch);
            tlas_res?;

            Ok(Self { blas, blas_buf, tlas, tlas_buf, vertex_buf, instance_buf })
        }

        fn destroy(self, ctx: &VkContext) {
            if let Some(destroy_as) = ctx.dev.destroy_acceleration_structure_khr {
                unsafe {
                    destroy_as(ctx.device, self.tlas, std::ptr::null());
                    destroy_as(ctx.device, self.blas, std::ptr::null());
                }
            }
            ctx.destroy_buffer_alloc(self.tlas_buf);
            ctx.destroy_buffer_alloc(self.blas_buf);
            ctx.destroy_buffer_alloc(self.instance_buf);
            ctx.destroy_buffer_alloc(self.vertex_buf);
        }
    }

    pub fn run(cfg: &Config) -> bool {
        let tris = build_triangles(cfg.triangles);
        let bvh = build_bvh4(&tris);
        let rays = build_rays(cfg.rays);
        let code = walk_code();
        let program = Program::new(&code, true).expect("walk program decodes");
        println!(
            "walk scene: {} triangles, {} BVH4 box32 nodes (depth {}, {} KiB), {} rays (interpreter diff over {} rays), {} timed iters (+{} warmup)",
            tris.len(),
            bvh.internal_nodes,
            bvh.max_depth,
            bvh.bytes.len().div_ceil(1024),
            rays.len(),
            cfg.diff_rays,
            cfg.iters,
            cfg.warmup,
        );

        let (interp_out, interp_ns_per_ray) =
            run_interpreter(&program, &bvh, &rays[..cfg.diff_rays]).expect("interpreter walk");
        let interp_hits = interp_out.iter().filter(|w| w[0] != MISS).count();
        println!(
            "  (a) interpreter: {} rays, {} hits, {:.1} ns/ray (CPU wall)",
            cfg.diff_rays, interp_hits, interp_ns_per_ray
        );

        if cfg.only_cpu {
            let options = ShaderOptions {
                stage: ShaderStage::Compute,
                wave64: true,
                vgprs: 32,
                workgroup_size: WALK_IO.threads,
                lds_bytes: WALK_IO.lds_bytes(),
                user_sgpr_count: 14,
                compute_rsrc2: WALK_IO.rsrc2,
                target: Target { gfx: HostGfx::Gfx10_3, ..Target::default() },
                ..ShaderOptions::default()
            };
            let compiled = translate_gfx10_to_spirv(&code, &options).expect("walk program translates");
            let rq_spv = ray_query_spirv();
            println!(
                "offline check ok: bvh64 SPIR-V {} words, ray_query SPIR-V {} words (no Vulkan opened)",
                compiled.words.len(),
                rq_spv.len()
            );
            return true;
        }

        let ctx = VkContext::global().expect("Vulkan");
        let host = ctx.host().generation().unwrap_or(HostGfx::Gfx12);
        let runner = Runner::new(ctx).expect("harness runner");
        runner
            .declare((4 << 20, 1 << 37))
            .expect("the driver maps memory at chosen addresses (VK_DRIVER_FILES of the patched Mesa)");

        let round_page = |n: usize| (n.max(1) + 0xffff) & !0xffff;
        let mut nodes_mem = bvh.bytes.clone();
        nodes_mem.resize(round_page(nodes_mem.len()), 0);
        let packed_rays = pack_rays(&rays);
        let mut rays_mem: Vec<u8> = packed_rays.iter().flat_map(|w| w.to_le_bytes()).collect();
        rays_mem.resize(round_page(rays_mem.len()), 0);
        let out_mem = vec![0u8; round_page(rays.len() * 16)];
        runner
            .place(&[(WALK_NODES, nodes_mem), (WALK_RAYS, rays_mem), (WALK_OUT, out_mem)])
            .expect("place walk memory");
        println!(
            "device: {} ({host:?}), timestamp_period={:.2} ns, VK_KHR_acceleration_structure={}, VK_KHR_ray_query={}",
            ctx.device_name, ctx.timestamp_period_ns, ctx.extensions.acceleration_structure, ctx.extensions.ray_query
        );

        let options = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            vgprs: 32,
            workgroup_size: WALK_IO.threads,
            lds_bytes: WALK_IO.lds_bytes(),
            user_sgpr_count: 14,
            compute_rsrc2: WALK_IO.rsrc2,
            target: ctx.host().shader_facts.target(host),
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &options).expect("walk program translates");
        let bvh_pipe = runner.pipeline(&compiled.words, true).expect("bvh64 walk pipeline");
        let push = walk_push(&bvh, rays.len() as u32);
        let groups = [rays.len().div_ceil(64) as u32, 1, 1];
        let out_slice = unsafe { std::slice::from_raw_parts_mut(WALK_OUT as *mut u32, rays.len() * 4) };
        out_slice.fill(0x5a5a_5a5a);
        runner.dispatch_title(bvh_pipe, &push, groups).expect("bvh64 walk dispatch");
        let bvh_out: Vec<[u32; 4]> = out_slice.as_chunks::<4>().0.to_vec();
        let bvh_times = runner
            .time_title(bvh_pipe, &push, groups, cfg.warmup, cfg.iters)
            .expect("bvh64 walk timing");
        let bvh_stats = summarize_timing(bvh_times, rays.len());
        runner.destroy(bvh_pipe);

        let diff_interp_bvh = diff_results(
            "interpreter",
            &interp_out,
            "bvh64",
            &bvh_out[..cfg.diff_rays],
            &rays[..cfg.diff_rays],
            cfg.every,
        );
        print_diff("diff interpreter vs bvh64", &diff_interp_bvh);
        let ok = diff_interp_bvh.close_agree == diff_interp_bvh.total;

        let mut rq_stats: Option<TimingStats> = None;
        let mut rq_hits: Option<usize> = None;
        if cfg.no_ray_query {
            println!("  (c) ray_query: skipped (--no-ray-query)");
        } else if !ctx.extensions.acceleration_structure || !ctx.extensions.ray_query {
            println!(
                "  (c) ray_query: unavailable on {} (acceleration_structure={}, ray_query={})",
                ctx.device_name, ctx.extensions.acceleration_structure, ctx.extensions.ray_query
            );
        } else {
            let accel = HostAccel::build(ctx, &tris).expect("build host BLAS/TLAS");
            let rq_rays_buf = runner.bound_buffer(rays.len() * 64).expect("rq ray buffer");
            unsafe {
                std::ptr::copy_nonoverlapping(
                    packed_rays.as_ptr().cast::<u8>(),
                    rq_rays_buf.mapped,
                    rays.len() * 64,
                );
            }
            let rq_out_buf = runner.bound_buffer(rays.len() * 16).expect("rq output buffer");
            unsafe { std::ptr::write_bytes(rq_out_buf.mapped, 0x5a, rays.len() * 16) };

            let seen = [
                Seen { binding: 0, held: Held::AccelerationStructure(accel.tlas) },
                Seen { binding: 1, held: Held::Storage(&rq_rays_buf) },
                Seen { binding: 2, held: Held::Storage(&rq_out_buf) },
            ];
            let rq_spv = ray_query_spirv();
            let rq_pipe = runner.native(&rq_spv, 64, &seen).expect("ray_query pipeline");
            runner.dispatch_native(&rq_pipe, &seen, groups).expect("ray_query dispatch");
            let rq_raw = unsafe { std::slice::from_raw_parts(rq_out_buf.mapped.cast::<u32>(), rays.len() * 4) };
            let rq_out: Vec<[u32; 4]> = rq_raw.as_chunks::<4>().0.to_vec();
            rq_hits = Some(rq_out.iter().filter(|w| w[0] != MISS).count());

            let rq_times = runner
                .time_native(&rq_pipe, &seen, groups, cfg.warmup, cfg.iters)
                .expect("ray_query timing");
            rq_stats = Some(summarize_timing(rq_times, rays.len()));

            runner.destroy_native(rq_pipe);
            ctx.destroy_buffer_alloc(rq_out_buf);
            ctx.destroy_buffer_alloc(rq_rays_buf);
            accel.destroy(ctx);

            let diff_interp_rq = diff_results(
                "interpreter",
                &interp_out,
                "ray_query",
                &rq_out[..cfg.diff_rays],
                &rays[..cfg.diff_rays],
                cfg.every,
            );
            print_diff("diff interpreter vs ray_query", &diff_interp_rq);
            let diff_bvh_rq = diff_results("bvh64", &bvh_out, "ray_query", &rq_out, &rays, cfg.every);
            print_diff("diff bvh64 vs ray_query", &diff_bvh_rq);
            // Report any hit/miss divergence loudly, but only fail exit status if interpreter vs bvh64 disagrees
            // (ray_query may have known f32 box/edge tie deltas on grazing rays, which are measured here).
        }

        let bvh_hits = bvh_out.iter().filter(|w| w[0] != MISS).count();
        println!("\n| path | rays | hits | median ns/ray | min ns/ray | mean ns/ray | median ms |");
        println!("|---|---:|---:|---:|---:|---:|---:|");
        println!(
            "| interpreter (CPU) | {} | {} | {:.2} | - | {:.2} | {:.3} |",
            cfg.diff_rays,
            interp_hits,
            interp_ns_per_ray,
            interp_ns_per_ray,
            interp_ns_per_ray * cfg.diff_rays as f64 / 1e6,
        );
        println!(
            "| bvh64 (GPU) | {} | {} | {:.3} | {:.3} | {:.3} | {:.4} |",
            rays.len(),
            bvh_hits,
            bvh_stats.median_ns_per_ray,
            bvh_stats.min_ns_per_ray,
            bvh_stats.mean_ns_per_ray,
            bvh_stats.median_ms,
        );
        if let (Some(stats), Some(hits)) = (rq_stats, rq_hits) {
            println!(
                "| ray_query (GPU) | {} | {} | {:.3} | {:.3} | {:.3} | {:.4} |",
                rays.len(),
                hits,
                stats.median_ns_per_ray,
                stats.min_ns_per_ray,
                stats.mean_ns_per_ray,
                stats.median_ms,
            );
            println!(
                "ratio bvh64 / ray_query (median): {:.2}x ({:.3} vs {:.3} ns/ray)",
                bvh_stats.median_ns_per_ray / stats.median_ns_per_ray.max(1e-9),
                bvh_stats.median_ns_per_ray,
                stats.median_ns_per_ray,
            );
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_shader::gfx10::exec::Trap;

    fn validate_spirv(words: &[u32], label: &str) {
        let mut child = std::process::Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn spirv-val");
        use std::io::Write;
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "spirv-val rejected {label}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn modelled(group: &Group, batch: &[Ray], regions: Regions) -> Vec<u8> {
        let nodes = scene();
        let program = Program::new(&code(group.wide), true).unwrap();
        let mut input = [0; 64 * 16];
        ray_input(group, batch, regions.nodes, &mut input);
        let mut shadow = Shadow::new(|addr, out: &mut [u8]| {
            if addr == regions.rays {
                put(out, 0, &input);
            } else if addr == regions.out {
                out.fill(0);
            } else if let Some(page) = addr
                .checked_sub(regions.nodes)
                .and_then(|offset| nodes.get(offset as usize..))
                .and_then(|tail| tail.get(..out.len()))
            {
                out.copy_from_slice(page);
            } else {
                return false;
            }
            true
        });
        let push = ray_push(group, regions);
        let ran = dispatch::Dispatch::new(&program, &RAY_IO, &push).run([1, 1, 1], &mut shadow, 1 << 16);
        assert!(ran.stuck.is_none() && !ran.late, "{}: {ran:?}", group.name);
        let page = shadow.written.remove(&regions.out).unwrap();
        assert!((0..64 * 16).all(|at| page.has(at)));
        page.bytes[..64 * 16].to_vec()
    }

}

mod host_rt_check {
    use super::*;
    use pengvin_gpu::host_rt::{
        D3D12_AS_TYPE_BOTTOM_LEVEL, D3D12_AS_TYPE_TOP_LEVEL, D3D12_BUILD_FLAG_PERFORM_UPDATE,
        D3D12_COPY_MODE_CLONE, D3D12_COPY_MODE_COMPACT, D3D12_POSTBUILD_COMPACTED_SIZE,
        HostRtEngine, MESHLET_FLIP_WINDING_BIT, OwnedBuild, OwnedGeometry, ROCKSTAR_MESHLET_IFMT,
        ROCKSTAR_QUANT24_VFMT, XboxBuildInputs, kernels,
    };
    use pengvin_gpu::vk::harness::{Held, Seen};
    use pengvin_gpu::vk::{VkBufferAlloc, VkError};

    const WALK_NODES: u64 = 0x08_0000_0000;
    const WALK_RAYS: u64 = 0x10_2000_0000;
    const WALK_OUT: u64 = 0x10_3000_0000;
    const WALK_IO: ComputeIo = ComputeIo { rsrc2: (14 << 1) | (1 << 7) | (32 << 15), threads: [64, 1, 1] };
    const TRI_ID_UV: u32 = 1 | (2 << 2);

    #[derive(Clone, Copy)]
    struct Aabb {
        min: [f32; 3],
        max: [f32; 3],
    }

    impl Aabb {
        fn empty() -> Self {
            Self { min: [f32::INFINITY; 3], max: [f32::NEG_INFINITY; 3] }
        }

        fn of_tri(tri: &[[f32; 3]; 3]) -> Self {
            let mut b = Self::empty();
            for p in tri {
                for c in 0..3 {
                    b.min[c] = b.min[c].min(p[c]);
                    b.max[c] = b.max[c].max(p[c]);
                }
            }
            b
        }

        fn union(self, other: Self) -> Self {
            Self {
                min: [
                    self.min[0].min(other.min[0]),
                    self.min[1].min(other.min[1]),
                    self.min[2].min(other.min[2]),
                ],
                max: [
                    self.max[0].max(other.max[0]),
                    self.max[1].max(other.max[1]),
                    self.max[2].max(other.max[2]),
                ],
            }
        }

        fn centroid(self) -> [f32; 3] {
            [
                0.5 * (self.min[0] + self.max[0]),
                0.5 * (self.min[1] + self.max[1]),
                0.5 * (self.min[2] + self.max[2]),
            ]
        }
    }

    pub struct ConsoleBvh4 {
        pub bytes: Vec<u8>,
        pub root_ptr: u32,
        pub internal_nodes: usize,
        pub max_depth: usize,
    }

    fn apply_xfm(m: &[[f32; 4]; 3], p: [f32; 3]) -> [f32; 3] {
        [
            m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2] + m[0][3],
            m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2] + m[1][3],
            m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2] + m[2][3],
        ]
    }

    fn make_grid_mesh(cols: usize, rows: usize, scale: f32) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
        let mut verts = Vec::with_capacity((cols + 1) * (rows + 1));
        for r in 0..=rows {
            for c in 0..=cols {
                let u = (c as f32 / cols as f32) * 2.0 - 1.0;
                let v = (r as f32 / rows as f32) * 2.0 - 1.0;
                let z = 0.25 * (u * 2.0).sin() * (v * 2.0).cos();
                verts.push([u * scale, v * scale, z * scale]);
            }
        }
        let mut tris = Vec::with_capacity(cols * rows * 2);
        for r in 0..rows {
            for c in 0..cols {
                let i0 = (r * (cols + 1) + c) as u32;
                let i1 = i0 + 1;
                let i2 = i0 + (cols + 1) as u32;
                let i3 = i2 + 1;
                tris.push([i0, i1, i2]);
                tris.push([i1, i3, i2]);
            }
        }
        (verts, tris)
    }

    fn encode_quant24(verts: &[[f32; 3]], swizzle: u32) -> ([u8; 32], Vec<u8>) {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for v in verts {
            for c in 0..3 {
                min[c] = min[c].min(v[c]);
                max[c] = max[c].max(v[c]);
            }
        }
        let chan = |v: [f32; 3]| -> [f32; 3] {
            match swizzle {
                0 => [v[2], v[1], v[0]],
                1 => [v[2], v[0], v[1]],
                _ => v,
            }
        };
        let b = chan(min);
        let hi = chan(max);
        let qmax = [16_777_215.0f32, 16_777_215.0, 65_535.0];
        let s = [
            ((hi[0] - b[0]).max(1e-6)) / qmax[0],
            ((hi[1] - b[1]).max(1e-6)) / qmax[1],
            ((hi[2] - b[2]).max(1e-6)) / qmax[2],
        ];
        let mut hdr = [0u8; 32];
        for k in 0..3 {
            hdr[k * 4..k * 4 + 4].copy_from_slice(&b[k].to_le_bytes());
            hdr[16 + k * 4..16 + k * 4 + 4].copy_from_slice(&s[k].to_le_bytes());
        }
        hdr[12..16].copy_from_slice(&swizzle.to_le_bytes());
        let mut data = Vec::with_capacity(verts.len() * 8);
        for &v in verts {
            let cv = chan(v);
            let q0 = (((cv[0] - b[0]) / s[0]).round().clamp(0.0, qmax[0])) as u32;
            let q1 = (((cv[1] - b[1]) / s[1]).round().clamp(0.0, qmax[1])) as u32;
            let q2 = (((cv[2] - b[2]) / s[2]).round().clamp(0.0, qmax[2])) as u32;
            let w0 = (q0 << 8) | (q1 & 0xFF);
            let w1 = (q2 << 16) | ((q1 >> 8) & 0xFFFF);
            data.extend_from_slice(&w0.to_le_bytes());
            data.extend_from_slice(&w1.to_le_bytes());
        }
        (hdr, data)
    }

    fn encode_meshlet_ib(tris: &[[u32; 3]], vcount: usize) -> Vec<u8> {
        assert!(vcount <= 128);
        let mut out = Vec::new();
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&(tris.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&[0u8; 16]);
        for &[i0, i1, i2] in tris {
            let packed = (i0 & 0x7F) | ((i1 & 0x7F) << 7) | ((i2 & 0x7F) << 14);
            out.extend_from_slice(&packed.to_le_bytes());
        }
        for v in 0..vcount {
            out.extend_from_slice(&(v as u16).to_le_bytes());
        }
        out
    }

    pub struct HostRtScene {
        pub blas0_verts: Vec<[f32; 3]>,
        pub blas0_indices: Vec<u16>,
        pub blas0_xfm: [[f32; 4]; 3],
        pub blas1_verts: Vec<[f32; 3]>,
        pub blas1_indices: Vec<u32>,
        pub blas1_xfm: [[f32; 4]; 3],
        pub blas2_q24_hdr: [u8; 32],
        pub blas2_q24_data: Vec<u8>,
        pub blas2_meshlet_ib: Vec<u8>,
        pub blas2_vcount: u32,
        pub blas2_tricount: u32,
        pub blas3_initial_verts: Vec<[f32; 3]>,
        pub blas3_updated_verts: Vec<[f32; 3]>,
        pub blas3_indices: Vec<u16>,
        pub blas4_verts: Vec<[f32; 3]>,
        pub blas4_indices: Vec<u16>,
        pub blas5_rehydrate_verts: Vec<[f32; 3]>,
        pub blas5_rehydrate_indices: Vec<u16>,
        pub instance_xfms: Vec<[[f32; 4]; 3]>,
        pub instance_base_tris: Vec<u32>,
        pub world_tris: Vec<[[f32; 3]; 3]>,
    }

    impl HostRtScene {
        pub fn build() -> Self {
            let (v0, t0) = make_grid_mesh(6, 6, 1.4);
            let blas0_indices: Vec<u16> = t0.iter().flat_map(|t| t.map(|i| i as u16)).collect();
            let blas0_xfm = [
                [0.8, -0.6, 0.0, 0.25],
                [0.6, 0.8, 0.0, -0.15],
                [0.0, 0.0, 1.0, 0.1],
            ];

            let (v1, t1) = make_grid_mesh(5, 5, 1.3);
            let blas1_indices: Vec<u32> = t1.iter().flat_map(|t| *t).collect();
            let blas1_xfm = [
                [1.0, 0.0, 0.0, -0.3],
                [0.0, 0.7, -0.7, 0.2],
                [0.0, 0.7, 0.7, -0.1],
            ];

            let (v2_raw, t2) = make_grid_mesh(6, 6, 1.5);
            let (blas2_q24_hdr, blas2_q24_data) = encode_quant24(&v2_raw, 0);
            let blas2_decoded =
                kernels::cpu_decode_quant24(&blas2_q24_hdr, &blas2_q24_data, v2_raw.len(), 8);
            let blas2_meshlet_ib = encode_meshlet_ib(&t2, v2_raw.len());
            let blas2_tris_flipped =
                kernels::cpu_decode_meshlet_ib(&blas2_meshlet_ib, t2.len(), v2_raw.len() as u32, true);

            let (v3_init, t3) = make_grid_mesh(5, 5, 1.2);
            let v3_upd: Vec<[f32; 3]> =
                v3_init.iter().map(|p| [p[0] * 1.15, p[1] + 0.35, p[2] - 0.2]).collect();
            let blas3_indices: Vec<u16> = t3.iter().flat_map(|t| t.map(|i| i as u16)).collect();

            let (v4, t4) = make_grid_mesh(6, 5, 1.2);
            let blas4_indices: Vec<u16> = t4.iter().flat_map(|t| t.map(|i| i as u16)).collect();

            let (v5, t5) = make_grid_mesh(5, 5, 1.3);
            let blas5_indices: Vec<u16> = t5.iter().flat_map(|t| t.map(|i| i as u16)).collect();

            let instance_xfms = vec![
                [[1.0, 0.0, 0.0, -3.5], [0.0, 1.0, 0.0, -2.5], [0.0, 0.0, 1.0, 0.0]],
                [[1.0, 0.0, 0.0, 3.2], [0.0, 1.0, 0.0, -2.2], [0.0, 0.0, 1.0, 0.5]],
                [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, -2.5]],
                [[1.0, 0.0, 0.0, -3.0], [0.0, 1.0, 0.0, 2.8], [0.0, 0.0, 1.0, 1.0]],
                [[1.0, 0.0, 0.0, 3.0], [0.0, 1.0, 0.0, 2.6], [0.0, 0.0, 1.0, -1.0]],
                [[0.0, -1.0, 0.0, 0.2], [1.0, 0.0, 0.0, 3.2], [0.0, 0.0, 1.0, 2.5]],
                [[1.0, 0.0, 0.0, 0.0], [0.0, 0.8, -0.6, -3.0], [0.0, 0.6, 0.8, 2.2]],
            ];

            let blas_local_tris: Vec<Vec<[[f32; 3]; 3]>> = vec![
                t0.iter()
                    .map(|&[a, b, c]| [
                        apply_xfm(&blas0_xfm, v0[a as usize]),
                        apply_xfm(&blas0_xfm, v0[b as usize]),
                        apply_xfm(&blas0_xfm, v0[c as usize]),
                    ])
                    .collect(),
                t1.iter()
                    .map(|&[a, b, c]| [
                        apply_xfm(&blas1_xfm, v1[a as usize]),
                        apply_xfm(&blas1_xfm, v1[b as usize]),
                        apply_xfm(&blas1_xfm, v1[c as usize]),
                    ])
                    .collect(),
                blas2_tris_flipped
                    .iter()
                    .map(|&[a, b, c]| [
                        blas2_decoded[a as usize],
                        blas2_decoded[b as usize],
                        blas2_decoded[c as usize],
                    ])
                    .collect(),
                t3.iter().map(|&[a, b, c]| [v3_upd[a as usize], v3_upd[b as usize], v3_upd[c as usize]]).collect(),
                t4.iter().map(|&[a, b, c]| [v4[a as usize], v4[b as usize], v4[c as usize]]).collect(),
                t4.iter().map(|&[a, b, c]| [v4[a as usize], v4[b as usize], v4[c as usize]]).collect(),
                t5.iter().map(|&[a, b, c]| [v5[a as usize], v5[b as usize], v5[c as usize]]).collect(),
            ];

            let mut world_tris = Vec::new();
            let mut instance_base_tris = Vec::new();
            for (inst_idx, local) in blas_local_tris.iter().enumerate() {
                instance_base_tris.push(world_tris.len() as u32);
                let xfm = &instance_xfms[inst_idx];
                for tri in local {
                    world_tris.push([
                        apply_xfm(xfm, tri[0]),
                        apply_xfm(xfm, tri[1]),
                        apply_xfm(xfm, tri[2]),
                    ]);
                }
            }

            Self {
                blas0_verts: v0,
                blas0_indices,
                blas0_xfm,
                blas1_verts: v1,
                blas1_indices,
                blas1_xfm,
                blas2_q24_hdr,
                blas2_q24_data,
                blas2_meshlet_ib,
                blas2_vcount: v2_raw.len() as u32,
                blas2_tricount: t2.len() as u32,
                blas3_initial_verts: v3_init,
                blas3_updated_verts: v3_upd,
                blas3_indices,
                blas4_verts: v4,
                blas4_indices,
                blas5_rehydrate_verts: v5,
                blas5_rehydrate_indices: blas5_indices,
                instance_xfms,
                instance_base_tris,
                world_tris,
            }
        }
    }

    pub fn build_rays(count: usize, instance_xfms: &[[[f32; 4]; 3]]) -> Vec<Ray> {
        let mut rng = Rng(0x9e37_79b9);
        let tmaxes = [100.0f32, 1000.0, 12.0, 6.5, 50.0, 1000.0, 16.0, 25.0];
        (0..count)
            .map(|k| {
                let face = (k / 16) % 6;
                let u = rng.within(-5.5, 5.5);
                let v = rng.within(-5.5, 5.5);
                let origin = match face {
                    0 => [-9.0, u, v],
                    1 => [9.0, u, v],
                    2 => [u, -9.0, v],
                    3 => [u, 9.0, v],
                    4 => [u, v, -9.0],
                    _ => [u, v, 9.0],
                };
                let aim = if k % 4 != 3 && !instance_xfms.is_empty() {
                    let m = instance_xfms[k % instance_xfms.len()];
                    [
                        m[0][3] + rng.within(-0.85, 0.85),
                        m[1][3] + rng.within(-0.85, 0.85),
                        m[2][3] + rng.within(-0.85, 0.85),
                    ]
                } else {
                    [rng.within(-5.5, 5.5), rng.within(-5.5, 5.5), rng.within(-5.5, 5.5)]
                };
                let d = [aim[0] - origin[0], aim[1] - origin[1], aim[2] - origin[2]];
                let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-6);
                Ray { tmax: tmaxes[k % tmaxes.len()], origin, dir: [d[0] / n, d[1] / n, d[2] / n] }
            })
            .collect()
    }

    pub fn build_bvh4(tris: &[[[f32; 3]; 3]]) -> ConsoleBvh4 {
        let leaf_bytes = tris.len() * 64;
        let boxes_base = (leaf_bytes + 127) & !127;
        let mut bytes = vec![0u8; boxes_base];
        let mut tri_aabbs = Vec::with_capacity(tris.len());
        let mut tri_centroids = Vec::with_capacity(tris.len());
        for (k, tri) in tris.iter().enumerate() {
            let corners = [tri[0], tri[1], tri[2], [0.0; 3], [0.0; 3]];
            triangles(&mut bytes, k * 64, &corners, TRI_ID_UV);
            let aabb = Aabb::of_tri(tri);
            tri_centroids.push(aabb.centroid());
            tri_aabbs.push(aabb);
        }

        fn split_half<'a>(ids: &'a mut [u32], centroids: &[[f32; 3]]) -> (&'a mut [u32], &'a mut [u32]) {
            let mut b = Aabb::empty();
            for &id in ids.iter() {
                let c = centroids[id as usize];
                for a in 0..3 {
                    b.min[a] = b.min[a].min(c[a]);
                    b.max[a] = b.max[a].max(c[a]);
                }
            }
            let ext = [b.max[0] - b.min[0], b.max[1] - b.min[1], b.max[2] - b.min[2]];
            let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
                0
            } else if ext[1] >= ext[2] {
                1
            } else {
                2
            };
            let mid = ids.len() / 2;
            ids.select_nth_unstable_by(mid, |&x, &y| {
                centroids[x as usize][axis].total_cmp(&centroids[y as usize][axis])
            });
            ids.split_at_mut(mid)
        }

        fn build_rec(
            ids: &mut [u32],
            tri_aabbs: &[Aabb],
            tri_centroids: &[[f32; 3]],
            bytes: &mut Vec<u8>,
            depth: usize,
            max_depth: &mut usize,
            internal: &mut usize,
        ) -> (u32, Aabb) {
            *max_depth = (*max_depth).max(depth);
            if ids.len() == 1 {
                let id = ids[0];
                return (id << 3, tri_aabbs[id as usize]);
            }
            let node_off = bytes.len();
            bytes.resize(node_off + 128, 0);
            *internal += 1;
            let mut buckets: Vec<&mut [u32]> = Vec::with_capacity(4);
            if ids.len() <= 4 {
                let mut rest = ids;
                while !rest.is_empty() {
                    let (one, tail) = rest.split_at_mut(1);
                    buckets.push(one);
                    rest = tail;
                }
            } else {
                let (left, right) = split_half(ids, tri_centroids);
                if left.len() >= 2 {
                    let (ll, lr) = split_half(left, tri_centroids);
                    buckets.push(ll);
                    buckets.push(lr);
                } else {
                    buckets.push(left);
                }
                if right.len() >= 2 {
                    let (rl, rr) = split_half(right, tri_centroids);
                    buckets.push(rl);
                    buckets.push(rr);
                } else {
                    buckets.push(right);
                }
            }
            let mut entries: Boxes = [(MISS, [f32::NAN; 3], [f32::NAN; 3]); 4];
            let mut whole = Aabb::empty();
            for (slot, bucket) in buckets.into_iter().enumerate() {
                let (ptr, aabb) =
                    build_rec(bucket, tri_aabbs, tri_centroids, bytes, depth + 1, max_depth, internal);
                entries[slot] = (ptr, aabb.min, aabb.max);
                whole = whole.union(aabb);
            }
            box32(bytes, node_off, &entries);
            (((node_off >> 3) as u32) | 5, whole)
        }

        let mut ids: Vec<u32> = (0..tris.len() as u32).collect();
        let (mut max_depth, mut internal_nodes) = (0, 0);
        let (root_ptr, _) =
            build_rec(&mut ids, &tri_aabbs, &tri_centroids, &mut bytes, 1, &mut max_depth, &mut internal_nodes);
        ConsoleBvh4 { bytes, root_ptr, internal_nodes, max_depth }
    }

    pub fn pack_rays(rays: &[Ray]) -> Vec<u32> {
        let mut out = vec![0u32; rays.len() * 16];
        for (k, ray) in rays.iter().enumerate() {
            let inv = ray.dir.map(|c| 1.0 / c);
            let dst = &mut out[k * 16..k * 16 + 16];
            dst[0] = ray.origin[0].to_bits();
            dst[1] = ray.origin[1].to_bits();
            dst[2] = ray.origin[2].to_bits();
            dst[3] = ray.tmax.to_bits();
            dst[4] = ray.dir[0].to_bits();
            dst[5] = ray.dir[1].to_bits();
            dst[6] = ray.dir[2].to_bits();
            dst[8] = inv[0].to_bits();
            dst[9] = inv[1].to_bits();
            dst[10] = inv[2].to_bits();
        }
        out
    }

    pub fn walk_push(bvh: &ConsoleBvh4, ray_count: u32) -> [u32; 64] {
        let mut push = [0u32; 64];
        push[0] = WALK_RAYS as u32;
        push[1] = (WALK_RAYS >> 32) as u32;
        push[2] = WALK_OUT as u32;
        push[3] = (WALK_OUT >> 32) as u32;
        push[4] = bvh.root_ptr;
        push[5] = (WALK_NODES >> 35) as u32;
        push[6] = ray_count;
        push[8..12].copy_from_slice(&TITLE);
        push
    }

    pub fn walk_shader_options(target: Target) -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            vgprs: 32,
            workgroup_size: WALK_IO.threads,
            lds_bytes: WALK_IO.lds_bytes(),
            user_sgpr_count: WALK_IO.user_sgprs(),
            compute_rsrc2: WALK_IO.rsrc2,
            target,
            ..ShaderOptions::default()
        }
    }

    struct Asm {
        words: Vec<u32>,
        labels: Vec<Option<usize>>,
        fixups: Vec<(usize, usize)>,
    }

    impl Asm {
        fn new() -> Self {
            Self { words: Vec::new(), labels: Vec::new(), fixups: Vec::new() }
        }
        fn label(&mut self) -> usize {
            let id = self.labels.len();
            self.labels.push(None);
            id
        }
        fn bind(&mut self, label: usize) {
            self.labels[label] = Some(self.words.len());
        }
        fn raw(&mut self, words: &[u32]) {
            self.words.extend_from_slice(words);
        }
        fn op(&mut self, name: &str, dst: Option<Arg>, src: &[Arg]) {
            let encoded = assemble(name, dst, src, Mods::default())
                .unwrap_or_else(|| panic!("failed to assemble {name}"));
            self.words.extend(encoded);
        }
        fn branch(&mut self, sopp_hi: u32, label: usize) {
            let at = self.words.len();
            self.words.push(sopp_hi);
            self.fixups.push((at, label));
        }
        fn finish(mut self) -> Vec<u8> {
            for (at, label) in self.fixups {
                let target = self.labels[label].expect("unbound label");
                let rel = (target as isize) - (at as isize + 1);
                let imm = i16::try_from(rel).expect("branch offset fits") as u16;
                self.words[at] |= u32::from(imm);
            }
            self.words.push(END);
            self.words.into_iter().flat_map(u32::to_le_bytes).collect()
        }
    }

    const S_BRANCH: u32 = 0xBF82_0000;
    const S_CBRANCH_EXECZ: u32 = 0xBF88_0000;
    const EXEC: u8 = 126;
    const VCC: u8 = 106;

    pub fn walk_code() -> Vec<u8> {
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

        a.op("v_lshlrev_b32", Some(Arg::V(25)), &[Arg::Code(128 + 2), Arg::V(0)]);
        a.op("v_lshl_add_u32", Some(Arg::V(2)), &[Arg::S(14), Arg::Code(128 + 6), Arg::V(0)]);
        a.op("v_cmp_lt_u32", None, &[Arg::V(2), Arg::S(6)]);
        a.op("s_and_b64", Some(Arg::S(EXEC)), &[Arg::S(EXEC), Arg::S(VCC)]);
        a.branch(S_CBRANCH_EXECZ, l_exit);
        a.op("s_mov_b64", Some(Arg::S(16)), &[Arg::S(EXEC)]);

        a.op("v_lshlrev_b32", Some(Arg::V(1)), &[Arg::Code(128 + 6), Arg::V(2)]);
        a.raw(&[0xdc38_8000, (16 << 24) | 1]);
        a.op("v_mov_b32", Some(Arg::V(7)), &[Arg::V(16)]);
        a.op("v_mov_b32", Some(Arg::V(8)), &[Arg::V(17)]);
        a.op("v_mov_b32", Some(Arg::V(9)), &[Arg::V(18)]);
        a.op("v_mov_b32", Some(Arg::V(6)), &[Arg::V(19)]);
        a.raw(&[0xdc38_8000 | 16, (10 << 24) | 1]);
        a.raw(&[0xdc38_8000 | 32, (13 << 24) | 1]);

        a.op("v_mov_b32", Some(Arg::V(26)), &[Arg::Lit(MISS)]);
        a.op("v_mov_b32", Some(Arg::V(30)), &[Arg::Lit(256)]);
        a.op("v_mov_b32", Some(Arg::V(31)), &[Arg::Code(128)]);
        a.op("v_mov_b32", Some(Arg::V(20)), &[Arg::V(26)]);
        a.op("v_mov_b32", Some(Arg::V(21)), &[Arg::V(6)]);
        a.op("v_mov_b32", Some(Arg::V(22)), &[Arg::V(31)]);
        a.op("v_mov_b32", Some(Arg::V(23)), &[Arg::V(31)]);

        a.raw(&[0xd834_0000, (26 << 8) | 25]);
        a.op("v_add_nc_u32", Some(Arg::V(24)), &[Arg::V(25), Arg::V(30)]);
        a.op("v_mov_b32", Some(Arg::V(4)), &[Arg::S(4)]);
        a.op("v_mov_b32", Some(Arg::V(5)), &[Arg::S(5)]);

        a.bind(l_loop);
        a.op("v_cmp_ne_u32", None, &[Arg::V(4), Arg::V(26)]);
        a.op("s_and_b64", Some(Arg::S(EXEC)), &[Arg::S(EXEC), Arg::S(VCC)]);
        a.branch(S_CBRANCH_EXECZ, l_done);

        a.raw(&[0xf19c_8f01, (2 << 16) | (16 << 8) | 4]);
        a.op("v_and_b32", Some(Arg::V(27)), &[Arg::Code(128 + 7), Arg::V(4)]);
        a.op("v_cmp_eq_u32", Some(Arg::S(18)), &[Arg::Code(128 + 5), Arg::V(27)]);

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
        a.op("v_cmp_ge_f32", Some(Arg::S(22)), &[Arg::V(29), Arg::V(31)]);
        a.op("v_cmp_lt_f32", None, &[Arg::V(29), Arg::V(6)]);
        a.op("s_and_b64", Some(Arg::S(VCC)), &[Arg::S(VCC), Arg::S(22)]);
        a.op("s_and_saveexec_b64", Some(Arg::S(22)), &[Arg::S(VCC)]);
        a.branch(S_CBRANCH_EXECZ, l_skip_hit);
        a.op("v_mov_b32", Some(Arg::V(6)), &[Arg::V(29)]);
        a.op("v_lshrrev_b32", Some(Arg::V(20)), &[Arg::Code(128 + 3), Arg::V(4)]);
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
        a.raw(&[0xd8d8_0000, (4 << 24) | 24]);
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

    pub fn ray_query_spirv() -> Vec<u32> {
        let mut w = vec![0x0723_0203, 0x0001_0500, 0, 86, 0];
        let mut op = |code: u32, args: &[u32]| {
            w.push((((args.len() + 1) as u32) << 16) | code);
            w.extend_from_slice(args);
        };
        let str_words = |s: &str| -> Vec<u32> {
            let mut b = s.as_bytes().to_vec();
            b.push(0);
            while !b.len().is_multiple_of(4) {
                b.push(0);
            }
            b.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect()
        };

        op(17, &[1]);
        op(17, &[4472]);
        op(10, &str_words("SPV_KHR_ray_query"));
        op(14, &[0, 1]);

        let mut ep = vec![5, 40];
        ep.extend(str_words("main"));
        ep.extend([13, 25, 21, 29]);
        op(15, &ep);
        op(16, &[40, 17, 64, 1, 1]);

        op(71, &[13, 11, 28]);
        op(72, &[17, 0, 35, 0]);
        op(72, &[17, 1, 35, 16]);
        op(72, &[17, 2, 35, 32]);
        op(72, &[17, 3, 35, 48]);
        op(71, &[18, 6, 64]);
        op(71, &[19, 2]);
        op(72, &[19, 0, 35, 0]);
        op(72, &[19, 0, 24]);
        op(71, &[21, 24]);
        op(71, &[21, 34, 0]);
        op(71, &[21, 33, 1]);
        op(71, &[25, 34, 0]);
        op(71, &[25, 33, 0]);
        op(71, &[26, 6, 16]);
        op(71, &[27, 2]);
        op(72, &[27, 0, 35, 0]);
        op(72, &[27, 0, 25]);
        op(71, &[29, 25]);
        op(71, &[29, 34, 0]);
        op(71, &[29, 33, 2]);

        op(19, &[1]);
        op(33, &[2, 1]);
        op(20, &[3]);
        op(21, &[4, 32, 0]);
        op(21, &[5, 32, 1]);
        op(22, &[6, 32]);
        op(23, &[7, 6, 2]);
        op(23, &[8, 6, 3]);
        op(23, &[9, 4, 3]);
        op(23, &[10, 4, 4]);

        op(32, &[11, 1, 9]);
        op(32, &[12, 1, 4]);
        op(59, &[11, 13, 1]);

        op(30, &[17, 10, 10, 10, 10]);
        op(29, &[18, 17]);
        op(30, &[19, 18]);
        op(32, &[20, 12, 19]);
        op(59, &[20, 21, 12]);
        op(32, &[22, 12, 10]);

        op(5341, &[23]);
        op(32, &[24, 0, 23]);
        op(59, &[24, 25, 0]);

        op(29, &[26, 10]);
        op(30, &[27, 26]);
        op(32, &[28, 12, 27]);
        op(59, &[28, 29, 12]);

        op(4472, &[30]);
        op(32, &[31, 7, 30]);

        op(43, &[4, 32, 0]);
        op(43, &[4, 33, 1]);
        op(43, &[4, 34, 0xFF]);
        op(43, &[4, 35, MISS]);
        op(43, &[5, 36, 0]);
        op(43, &[5, 37, 1]);
        op(43, &[6, 38, 0]);

        op(54, &[1, 40, 0, 2]);
        op(248, &[41]);
        op(59, &[31, 42, 7]);

        op(65, &[12, 43, 13, 32]);
        op(61, &[4, 44, 43]);
        op(68, &[4, 45, 21, 0]);
        op(174, &[3, 46, 44, 45]);
        op(247, &[48, 0]);
        op(250, &[46, 47, 48]);
        op(248, &[47]);
        op(253, &[]);

        op(248, &[48]);
        op(65, &[22, 49, 21, 36, 44, 36]);
        op(61, &[10, 50, 49]);
        op(65, &[22, 51, 21, 36, 44, 37]);
        op(61, &[10, 52, 51]);

        op(79, &[9, 53, 50, 50, 0, 1, 2]);
        op(124, &[8, 54, 53]);
        op(81, &[4, 55, 50, 3]);
        op(124, &[6, 56, 55]);
        op(79, &[9, 57, 52, 52, 0, 1, 2]);
        op(124, &[8, 58, 57]);

        op(61, &[23, 59, 25]);
        op(4473, &[42, 59, 33, 34, 54, 38, 58, 56]);
        op(249, &[60]);

        op(248, &[60]);
        op(246, &[63, 62, 0]);
        op(249, &[61]);
        op(248, &[61]);
        op(4477, &[3, 64, 42]);
        op(250, &[64, 62, 63]);
        op(248, &[62]);
        op(249, &[60]);

        op(248, &[63]);
        op(80, &[10, 65, 35, 55, 32, 32]);
        op(4479, &[4, 66, 42, 37]);
        op(170, &[3, 67, 66, 33]);
        op(247, &[69, 0]);
        op(250, &[67, 68, 69]);

        op(248, &[68]);
        op(6023, &[4, 70, 42, 37]);
        op(6019, &[4, 81, 42, 37]);
        op(128, &[4, 82, 81, 70]);
        op(6018, &[6, 71, 42, 37]);
        op(124, &[4, 72, 71]);
        op(6024, &[7, 73, 42, 37]);
        op(81, &[6, 74, 73, 0]);
        op(124, &[4, 75, 74]);
        op(81, &[6, 76, 73, 1]);
        op(124, &[4, 77, 76]);
        op(80, &[10, 78, 82, 72, 75, 77]);
        op(249, &[69]);

        op(248, &[69]);
        op(245, &[10, 79, 65, 63, 78, 68]);
        op(65, &[22, 80, 29, 36, 44]);
        op(62, &[80, 79]);
        op(253, &[]);
        op(56, &[]);
        w
    }

    pub fn run_interpreter_walk(bvh: &ConsoleBvh4, rays: &[Ray]) -> Vec<[u32; 4]> {
        let code = walk_code();
        let program = Program::new(&code, true).expect("walk_code decodes");
        let ray_bytes: Vec<u8> = pack_rays(rays).into_iter().flat_map(u32::to_le_bytes).collect();
        let out_bytes_len = rays.len() * 16;
        let nodes_end = WALK_NODES + bvh.bytes.len() as u64;
        let rays_end = WALK_RAYS + ray_bytes.len() as u64;
        let out_end = WALK_OUT + out_bytes_len as u64;

        let mut shadow = Shadow::new(|addr, out: &mut [u8]| {
            if addr >= WALK_NODES && addr < nodes_end {
                let off = (addr - WALK_NODES) as usize;
                let n = out.len().min(bvh.bytes.len() - off);
                out[..n].copy_from_slice(&bvh.bytes[off..off + n]);
                out[n..].fill(0);
                true
            } else if addr >= WALK_RAYS && addr < rays_end {
                let off = (addr - WALK_RAYS) as usize;
                let n = out.len().min(ray_bytes.len() - off);
                out[..n].copy_from_slice(&ray_bytes[off..off + n]);
                out[n..].fill(0);
                true
            } else if addr >= WALK_OUT && addr < out_end {
                out.fill(0);
                true
            } else {
                false
            }
        });

        let groups = [rays.len().div_ceil(64) as u32, 1, 1];
        let push = walk_push(bvh, rays.len() as u32);
        let ran = dispatch::Dispatch::new(&program, &WALK_IO, &push).run(groups, &mut shadow, 1 << 24);
        assert!(ran.stuck.is_none() && !ran.late, "interpreter walk failed: {ran:?}");

        let mut out = vec![[0u32; 4]; rays.len()];
        for (idx, dst) in out.iter_mut().enumerate() {
            let base = WALK_OUT + (idx as u64) * 16;
            let page = base & !(PAGE as u64 - 1);
            let off = (base - page) as usize;
            let w = shadow.written.get(&page).expect("missing written output page");
            for c in 0..4 {
                dst[c] = u32::from_le_bytes(w.bytes[off + 4 * c..off + 4 * c + 4].try_into().unwrap());
            }
        }
        out
    }

    #[cfg(test)]
    pub fn brute_force(tris: &[[[f32; 3]; 3]], ray: &Ray) -> [u32; 4] {
        let mut best_prim = MISS;
        let mut best_t = ray.tmax;
        let mut best_u = 0.0f32;
        let mut best_v = 0.0f32;
        for (idx, &[v0, v1, v2]) in tris.iter().enumerate() {
            let e1 = [v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]];
            let e2 = [v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]];
            let p = [
                ray.dir[1] * e2[2] - ray.dir[2] * e2[1],
                ray.dir[2] * e2[0] - ray.dir[0] * e2[2],
                ray.dir[0] * e2[1] - ray.dir[1] * e2[0],
            ];
            let det = e1[0] * p[0] + e1[1] * p[1] + e1[2] * p[2];
            if det.abs() < 1e-12 {
                continue;
            }
            let inv_det = 1.0 / det;
            let s = [ray.origin[0] - v0[0], ray.origin[1] - v0[1], ray.origin[2] - v0[2]];
            let u = (s[0] * p[0] + s[1] * p[1] + s[2] * p[2]) * inv_det;
            if !(0.0..=1.0).contains(&u) {
                continue;
            }
            let q = [
                s[1] * e1[2] - s[2] * e1[1],
                s[2] * e1[0] - s[0] * e1[2],
                s[0] * e1[1] - s[1] * e1[0],
            ];
            let v = (ray.dir[0] * q[0] + ray.dir[1] * q[1] + ray.dir[2] * q[2]) * inv_det;
            if v < 0.0 || u + v > 1.0 {
                continue;
            }
            let t = (e2[0] * q[0] + e2[1] * q[1] + e2[2] * q[2]) * inv_det;
            if t >= 0.0 && t < best_t {
                best_prim = idx as u32;
                best_t = t;
                best_u = u;
                best_v = v;
            }
        }
        [best_prim, best_t.to_bits(), best_u.to_bits(), best_v.to_bits()]
    }

    #[cfg(test)]
    pub fn validate_spirv(label: &str, words: &[u32]) {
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

    fn upload(ctx: &VkContext, bytes: &[u8]) -> Result<VkBufferAlloc, VkError> {
        let alloc = ctx.create_buffer(
            (bytes.len() as u64).max(64),
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
                | VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_BIT_KHR,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            true,
        )?;
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), alloc.mapped, bytes.len()) };
        Ok(alloc)
    }

    fn to_bytes<T: Copy>(slice: &[T]) -> &[u8] {
        unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice)) }
    }

    fn compare_results(label: &str, a: &[[u32; 4]], b: &[[u32; 4]], every: bool) -> bool {
        let (mut verdict_ok, mut prim_ok, mut close_ok, mut exact_ok, mut hits) = (0, 0, 0, 0, 0);
        let (mut max_dt, mut max_duv) = (0.0f32, 0.0f32);
        let mut diffs = Vec::new();
        for (i, (&ra, &rb)) in a.iter().zip(b).enumerate() {
            let hit_a = ra[0] != MISS;
            let hit_b = rb[0] != MISS;
            if hit_a {
                hits += 1;
            }
            let same_verdict = hit_a == hit_b;
            let same_prim = same_verdict && (!hit_a || ra[0] == rb[0]);
            let close = if !same_prim {
                false
            } else if !hit_a {
                true
            } else {
                let ta = f32::from_bits(ra[1]);
                let tb = f32::from_bits(rb[1]);
                let ua = f32::from_bits(ra[2]);
                let ub = f32::from_bits(rb[2]);
                let va = f32::from_bits(ra[3]);
                let vb = f32::from_bits(rb[3]);
                max_dt = max_dt.max((ta - tb).abs());
                max_duv = max_duv.max((ua - ub).abs()).max((va - vb).abs());
                near(ta, tb) && near(ua, ub) && near(va, vb)
            };
            verdict_ok += usize::from(same_verdict);
            prim_ok += usize::from(same_prim);
            close_ok += usize::from(close);
            exact_ok += usize::from(ra == rb);
            if !close && (every || diffs.len() < 8) {
                diffs.push(format!("  ray {i}: left={ra:08x?} right={rb:08x?}"));
            }
        }
        println!(
            "{label}: {verdict_ok}/{total} hit/miss ({hits} hits), {prim_ok}/{total} prim, {close_ok}/{total} within 1e-4 (max |dt|={max_dt:.2e}, max |duv|={max_duv:.2e}), {exact_ok}/{total} exact bits",
            total = a.len()
        );
        for d in diffs {
            println!("{d}");
        }
        close_ok == a.len()
    }

    pub fn run(args: &[String]) {
        let mut ray_count = 4096usize;
        let mut iters = 10u32;
        let mut warmup = 2u32;
        let mut every = false;
        let mut only_cpu = false;
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--host-rt" => {}
                "--every" => every = true,
                "--only-cpu" => only_cpu = true,
                "--rays" if i + 1 < args.len() => {
                    i += 1;
                    ray_count = args[i].parse().expect("valid --rays");
                }
                "--iters" if i + 1 < args.len() => {
                    i += 1;
                    iters = args[i].parse().expect("valid --iters");
                }
                "--warmup" if i + 1 < args.len() => {
                    i += 1;
                    warmup = args[i].parse().expect("valid --warmup");
                }
                other => {
                    eprintln!("unknown --host-rt arg: {other}\n{USAGE}");
                    std::process::exit(2);
                }
            }
            i += 1;
        }

        let scene = HostRtScene::build();
        let bvh = build_bvh4(&scene.world_tris);
        let rays = build_rays(ray_count, &scene.instance_xfms);
        println!(
            "host-rt scene: {} world triangles across 7 instances, {} console box32 nodes (depth {}), {} rays",
            scene.world_tris.len(),
            bvh.internal_nodes,
            bvh.max_depth,
            rays.len()
        );

        let interp_out = run_interpreter_walk(&bvh, &rays);
        if only_cpu {
            let hits = interp_out.iter().filter(|r| r[0] != MISS).count();
            println!("interpreter: {hits}/{} hits", rays.len());
            return;
        }

        let ctx = VkContext::global().expect("Vulkan");
        assert!(
            ctx.extensions.acceleration_structure && ctx.extensions.ray_query,
            "GPU lacks VK_KHR_acceleration_structure / VK_KHR_ray_query"
        );
        let host = ctx.host().generation().unwrap_or(HostGfx::Gfx12);
        let runner = Runner::new(ctx).expect("harness runner");
        runner.declare((4 << 20, 1 << 37)).expect("identity space");

        let align_page = |n: usize| (n.max(PAGE) + PAGE - 1) & !(PAGE - 1);
        let mut nodes_mem = vec![0u8; align_page(bvh.bytes.len())];
        nodes_mem[..bvh.bytes.len()].copy_from_slice(&bvh.bytes);
        let ray_words = pack_rays(&rays);
        let mut rays_mem = vec![0u8; align_page(ray_words.len() * 4)];
        for (k, w) in ray_words.iter().enumerate() {
            rays_mem[4 * k..4 * k + 4].copy_from_slice(&w.to_le_bytes());
        }
        let out_mem = vec![0u8; align_page(rays.len() * 16)];
        runner
            .place(&[(WALK_NODES, nodes_mem), (WALK_RAYS, rays_mem), (WALK_OUT, out_mem)])
            .expect("place walk memory");

        let walk_bytes = walk_code();
        let compiled =
            translate_gfx10_to_spirv(&walk_bytes, &walk_shader_options(ctx.host().shader_facts.target(host))).expect("walk_code translates");
        let walk_pipe = runner.pipeline(&compiled.words, true).expect("walk pipeline");
        let push = walk_push(&bvh, rays.len() as u32);
        let groups = [rays.len().div_ceil(64) as u32, 1, 1];
        runner.dispatch_title(walk_pipe, &push, groups).expect("bvh64 walk dispatch");
        let bvh64_out: Vec<[u32; 4]> = unsafe {
            std::slice::from_raw_parts(WALK_OUT as *const [u32; 4], rays.len()).to_vec()
        };
        let bvh64_ns = runner.time_title(walk_pipe, &push, groups, warmup, iters).expect("time bvh64");
        runner.destroy(walk_pipe);

        let mut engine = HostRtEngine::new(ctx).expect("HostRtEngine");
        let mut bufs: Vec<VkBufferAlloc> = Vec::new();

        let b0_vb = upload(ctx, to_bytes(&scene.blas0_verts)).unwrap();
        let b0_ib = upload(ctx, to_bytes(&scene.blas0_indices)).unwrap();
        let b0_xfm = upload(ctx, to_bytes(&scene.blas0_xfm)).unwrap();

        let b1_vb = upload(ctx, to_bytes(&scene.blas1_verts)).unwrap();
        let b1_ib = upload(ctx, to_bytes(&scene.blas1_indices)).unwrap();
        let mut b1_xfm_padded = vec![0u8; 4 + 48];
        b1_xfm_padded[4..52].copy_from_slice(to_bytes(&scene.blas1_xfm));
        let b1_xfm = upload(ctx, &b1_xfm_padded).unwrap();

        let mut b2_q24_all = Vec::with_capacity(32 + scene.blas2_q24_data.len());
        b2_q24_all.extend_from_slice(&scene.blas2_q24_hdr);
        b2_q24_all.extend_from_slice(&scene.blas2_q24_data);
        let b2_vb = upload(ctx, &b2_q24_all).unwrap();
        let b2_ib = upload(ctx, &scene.blas2_meshlet_ib).unwrap();

        let b3_vb_init = upload(ctx, to_bytes(&scene.blas3_initial_verts)).unwrap();
        let b3_vb_upd = upload(ctx, to_bytes(&scene.blas3_updated_verts)).unwrap();
        let b3_ib = upload(ctx, to_bytes(&scene.blas3_indices)).unwrap();

        let b4_vb = upload(ctx, to_bytes(&scene.blas4_verts)).unwrap();
        let b4_ib = upload(ctx, to_bytes(&scene.blas4_indices)).unwrap();

        let b5_vb = upload(ctx, to_bytes(&scene.blas5_rehydrate_verts)).unwrap();
        let b5_ib = upload(ctx, to_bytes(&scene.blas5_rehydrate_indices)).unwrap();

        const VA_B0: u64 = 0x1_0000_0000;
        const VA_B1: u64 = 0x1_0001_0000;
        const VA_B2: u64 = 0x1_0002_0000;
        const VA_B3: u64 = 0x1_0003_0000;
        const VA_B4_SRC: u64 = 0x1_0004_0000;
        const VA_B4_COMPACT: u64 = 0x1_0005_0000;
        const VA_B4_CLONE: u64 = 0x1_0006_0000;
        const VA_B5_REHYDRATE: u64 = 0x1_0007_0000;
        const VA_TLAS: u64 = 0x1_0010_0000;

        let b0_geom = OwnedGeometry::Triangles {
            flags: 1,
            transform3x4: b0_xfm.device_address,
            index_format: 57,
            vertex_format: 6,
            index_count: scene.blas0_indices.len() as u32,
            vertex_count: scene.blas0_verts.len() as u32,
            index_buffer: b0_ib.device_address,
            vertex_buffer: b0_vb.device_address,
            vertex_stride: 12,
        };
        let prebuild_blas = engine
            .prebuild_info(
                &XboxBuildInputs {
                    kind: D3D12_AS_TYPE_BOTTOM_LEVEL,
                    flags: 4,
                    num_descs: 1,
                    descs_layout: 0,
                    descs: 0,
                },
                std::slice::from_ref(&b0_geom),
            )
            .expect("prebuild_info BLAS");
        assert!(prebuild_blas.result_data_max_size >= 256);

        let batch1 = vec![
            OwnedBuild {
                dest_va: VA_B0,
                source_va: 0,
                scratch_va: 0,
                is_tlas: false,
                is_rehydrate: false,
                flags: 4,
                num_descs: 1,
                instance_descs_va: 0,
                geometries: vec![b0_geom],
                postbuild: Vec::new(),
            },
            OwnedBuild {
                dest_va: VA_B1,
                source_va: 0,
                scratch_va: 0,
                is_tlas: false,
                is_rehydrate: false,
                flags: 4,
                num_descs: 1,
                instance_descs_va: 0,
                geometries: vec![OwnedGeometry::Triangles {
                    flags: 1,
                    transform3x4: b1_xfm.device_address + 4,
                    index_format: 42,
                    vertex_format: 6,
                    index_count: scene.blas1_indices.len() as u32,
                    vertex_count: scene.blas1_verts.len() as u32,
                    index_buffer: b1_ib.device_address,
                    vertex_buffer: b1_vb.device_address,
                    vertex_stride: 12,
                }],
                postbuild: Vec::new(),
            },
            OwnedBuild {
                dest_va: VA_B2,
                source_va: 0,
                scratch_va: 0,
                is_tlas: false,
                is_rehydrate: false,
                flags: 4,
                num_descs: 1,
                instance_descs_va: 0,
                geometries: vec![OwnedGeometry::Triangles {
                    flags: 1,
                    transform3x4: 0,
                    index_format: ROCKSTAR_MESHLET_IFMT,
                    vertex_format: ROCKSTAR_QUANT24_VFMT,
                    index_count: scene.blas2_tricount * 3,
                    vertex_count: scene.blas2_vcount,
                    index_buffer: b2_ib.device_address,
                    vertex_buffer: b2_vb.device_address + 32,
                    vertex_stride: 8 | MESHLET_FLIP_WINDING_BIT,
                }],
                postbuild: Vec::new(),
            },
            OwnedBuild {
                dest_va: VA_B3,
                source_va: 0,
                scratch_va: 0,
                is_tlas: false,
                is_rehydrate: false,
                flags: 1 | 4,
                num_descs: 1,
                instance_descs_va: 0,
                geometries: vec![OwnedGeometry::Triangles {
                    flags: 1,
                    transform3x4: 0,
                    index_format: 57,
                    vertex_format: 6,
                    index_count: scene.blas3_indices.len() as u32,
                    vertex_count: scene.blas3_initial_verts.len() as u32,
                    index_buffer: b3_ib.device_address,
                    vertex_buffer: b3_vb_init.device_address,
                    vertex_stride: 12,
                }],
                postbuild: Vec::new(),
            },
            OwnedBuild {
                dest_va: VA_B4_SRC,
                source_va: 0,
                scratch_va: 0,
                is_tlas: false,
                is_rehydrate: false,
                flags: 2 | 4,
                num_descs: 1,
                instance_descs_va: 0,
                geometries: vec![OwnedGeometry::Triangles {
                    flags: 1,
                    transform3x4: 0,
                    index_format: 57,
                    vertex_format: 6,
                    index_count: scene.blas4_indices.len() as u32,
                    vertex_count: scene.blas4_verts.len() as u32,
                    index_buffer: b4_ib.device_address,
                    vertex_buffer: b4_vb.device_address,
                    vertex_stride: 12,
                }],
                postbuild: vec![(0, D3D12_POSTBUILD_COMPACTED_SIZE)],
            },
            OwnedBuild {
                dest_va: VA_B5_REHYDRATE,
                source_va: 0,
                scratch_va: 0,
                is_tlas: false,
                is_rehydrate: true,
                flags: 4,
                num_descs: 1,
                instance_descs_va: 0,
                geometries: vec![OwnedGeometry::Triangles {
                    flags: 1,
                    transform3x4: 0,
                    index_format: 57,
                    vertex_format: 6,
                    index_count: scene.blas5_rehydrate_indices.len() as u32,
                    vertex_count: scene.blas5_rehydrate_verts.len() as u32,
                    index_buffer: b5_ib.device_address,
                    vertex_buffer: b5_vb.device_address,
                    vertex_stride: 12,
                }],
                postbuild: Vec::new(),
            },
        ];

        let mut held1 = None;
        ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
            let (_, pinned) = engine.record_build_batch(cmd, &batch1).map_err(VkError::Unsupported)?;
            held1 = Some(pinned);
            Ok(())
        })
        .expect("HostRtEngine batch 1");
        drop(held1);

        let update_b3 = OwnedBuild {
            dest_va: VA_B3,
            source_va: VA_B3,
            scratch_va: 0,
            is_tlas: false,
            is_rehydrate: false,
            flags: 1 | 4 | D3D12_BUILD_FLAG_PERFORM_UPDATE,
            num_descs: 1,
            instance_descs_va: 0,
            geometries: vec![OwnedGeometry::Triangles {
                flags: 1,
                transform3x4: 0,
                index_format: 57,
                vertex_format: 6,
                index_count: scene.blas3_indices.len() as u32,
                vertex_count: scene.blas3_updated_verts.len() as u32,
                index_buffer: b3_ib.device_address,
                vertex_buffer: b3_vb_upd.device_address,
                vertex_stride: 12,
            }],
            postbuild: Vec::new(),
        };

        let inst_console_vas =
            [VA_B0, VA_B1, VA_B2, VA_B3, VA_B4_COMPACT, VA_B4_CLONE, VA_B5_REHYDRATE];
        let mut instances: Vec<VkAccelerationStructureInstanceKHR> =
            Vec::with_capacity(inst_console_vas.len());
        for (idx, &console_va) in inst_console_vas.iter().enumerate() {
            instances.push(VkAccelerationStructureInstanceKHR {
                transform: VkTransformMatrixKHR { matrix: scene.instance_xfms[idx] },
                instanceCustomIndexAndMask: (scene.instance_base_tris[idx] & 0x00FF_FFFF) | (0xFF << 24),
                instanceShaderBindingTableRecordOffsetAndFlags: 0,
                accelerationStructureReference: console_va,
            });
        }
        let inst_buf = upload(ctx, to_bytes(&instances)).unwrap();
        let tlas_build = OwnedBuild {
            dest_va: VA_TLAS,
            source_va: 0,
            scratch_va: 0,
            is_tlas: true,
            is_rehydrate: false,
            flags: 4,
            num_descs: instances.len() as u32,
            instance_descs_va: inst_buf.device_address,
            geometries: Vec::new(),
            postbuild: Vec::new(),
        };
        let _ = engine
            .prebuild_info(
                &XboxBuildInputs {
                    kind: D3D12_AS_TYPE_TOP_LEVEL,
                    flags: 4,
                    num_descs: instances.len() as u32,
                    descs_layout: 0,
                    descs: inst_buf.device_address,
                },
                &[],
            )
            .expect("prebuild_info TLAS");

        let mut held2 = pengvin_gpu::host_rt::pool::PinnedResources::default();
        ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
            let (_, p_upd) = engine.record_build(cmd, &update_b3).map_err(VkError::Unsupported)?;
            held2.extend(p_upd);
            let (_, p_cmp) = engine
                .record_copy(cmd, VA_B4_COMPACT, VA_B4_SRC, D3D12_COPY_MODE_COMPACT)
                .map_err(VkError::Unsupported)?;
            held2.extend(p_cmp);
            let (_, p_cln) = engine
                .record_copy(cmd, VA_B4_CLONE, VA_B4_SRC, D3D12_COPY_MODE_CLONE)
                .map_err(VkError::Unsupported)?;
            held2.extend(p_cln);
            let (_, p_tl) = engine.record_build(cmd, &tlas_build).map_err(VkError::Unsupported)?;
            held2.extend(p_tl);
            Ok(())
        })
        .expect("HostRtEngine update/copy/tlas");
        drop(held2);

        let tlas = engine.lookup_tlas(VA_TLAS).expect("host TLAS registered");
        let rq_rays = upload(ctx, to_bytes(&ray_words)).unwrap();
        let rq_out_buf = runner.buffer(rays.len() * 16).unwrap();
        let seen = [
            Seen { binding: 0, held: Held::AccelerationStructure(tlas.handle) },
            Seen { binding: 1, held: Held::Storage(&rq_rays) },
            Seen { binding: 2, held: Held::Storage(&rq_out_buf) },
        ];
        let rq_pipe = runner.native(&ray_query_spirv(), 64, &seen).expect("ray_query pipeline");
        runner.dispatch_native(&rq_pipe, &seen, groups).expect("ray_query dispatch");
        let rq_out: Vec<[u32; 4]> = unsafe {
            std::slice::from_raw_parts(rq_out_buf.mapped.cast::<[u32; 4]>(), rays.len()).to_vec()
        };
        let rq_ns = runner.time_native(&rq_pipe, &seen, groups, warmup, iters).expect("time ray_query");
        runner.destroy_native(rq_pipe);

        let stats = engine.stats();
        println!(
            "HostRtEngine stats: prebuild={} blas={} updates={} rehydrates={} tlas={} copies={} quant24={} meshlet={} xfm_copies={} failures={}",
            stats.prebuild_calls,
            stats.blas_builds,
            stats.blas_updates,
            stats.blas_rehydrates,
            stats.tlas_builds,
            stats.copies,
            stats.quant24_dispatches,
            stats.meshlet_dispatches,
            stats.transform_copies,
            stats.failures
        );
        let c = stats.compact_blas;
        println!(
            "HostRtEngine BLAS compaction: requests={} shrunk={} kept={} (not_allowed={} size_unknown={} not_smaller={}) pre={}B post={}B saved={}B; compact sources still live={}B; live AS={}B",
            c.requests,
            c.shrunk,
            c.kept(),
            c.not_allowed,
            c.size_unknown,
            c.not_smaller,
            c.src_bytes,
            c.dst_bytes,
            c.saved_bytes(),
            stats.compact_src_live_bytes,
            stats.live_as_bytes
        );

        let ok1 = compare_results("interpreter vs bvh64", &interp_out, &bvh64_out, every);
        let ok2 = compare_results("interpreter vs host_rt", &interp_out, &rq_out, every);
        let ok3 = compare_results("bvh64 vs host_rt", &bvh64_out, &rq_out, every);
        let median = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v.get(v.len() / 2).copied().unwrap_or(0.0)
        };
        let bvh_med = median(bvh64_ns);
        let rq_med = median(rq_ns);
        println!(
            "timing (median over {iters} iters): bvh64={:.3} ms ({:.2} ns/ray), host_rt={:.3} ms ({:.2} ns/ray)",
            bvh_med / 1e6,
            bvh_med / rays.len() as f64,
            rq_med / 1e6,
            rq_med / rays.len() as f64
        );

        bufs.extend([
            b0_vb, b0_ib, b0_xfm, b1_vb, b1_ib, b1_xfm, b2_vb, b2_ib, b3_vb_init, b3_vb_upd,
            b3_ib, b4_vb, b4_ib, b5_vb, b5_ib, inst_buf, rq_rays, rq_out_buf,
        ]);
        for b in bufs {
            ctx.destroy_buffer_alloc(b);
        }
        if !(ok1 && ok2 && ok3 && stats.failures == 0) {
            std::process::exit(1);
        }
    }
}
