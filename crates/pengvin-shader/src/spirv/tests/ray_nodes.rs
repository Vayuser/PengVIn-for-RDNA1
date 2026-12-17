use std::collections::HashMap;

use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
use crate::harness::Mode;
use crate::harness::asm::{Arg, Mods, assemble};

use super::super::ops::OP_FUNCTION;
use super::super::{
    Addresses, Descriptors, RayNodes, ShaderOptions, ShaderStage, Target, translate_gfx10_to_spirv,
};
use super::{S_ENDPGM, assert_spirv_valid, simt, spirv_insts, words_to_bytes};

pub(super) const LANES: usize = 32;
const RAYS: u32 = 0x1_0000;
const OUT: u32 = 64;
const NODES: u32 = 0x10_0000;
const MISS: u32 = u32::MAX;
const CORNERS: [[usize; 3]; 4] = [[0, 1, 2], [1, 3, 2], [2, 3, 4], [2, 4, 0]];

fn a(name: &str, dst: Arg, src: &[Arg]) -> Vec<u32> {
    assemble(name, Some(dst), src, Mods::default()).unwrap()
}

pub(super) fn program() -> Vec<u8> {
    let mut words = Vec::new();
    for (k, w) in [0, 1 << 31, 0, 8 << 28 | 1 << 24].into_iter().enumerate() {
        words.extend(a("s_mov_b32", Arg::S(8 + k as u8), &[Arg::Lit(w)]));
    }
    words.extend(a(
        "v_lshlrev_b32",
        Arg::V(16),
        &[Arg::Code(128 + 7), Arg::V(0)],
    ));
    words.extend(a("v_add_nc_u32", Arg::V(16), &[Arg::Lit(RAYS), Arg::V(16)]));
    words.extend(a("v_mov_b32", Arg::V(17), &[Arg::Code(128)]));
    for k in 0..11u32 {
        // global_load_dword v[4 + k], v[16:17], off offset:4k
        words.extend([0xDC30_8000 | (4 * k), (4 + k) << 24 | 0x7D << 16 | 16]);
    }
    words.push(0xBF8C_0000);
    words.extend([0xF198_8F01, 0x0002_0004]);
    // global_store_dwordx4 v[16:17], v[0:3], off offset:64
    words.extend([0xDC78_8000 | OUT, 0x007D_0010]);
    words.push(S_ENDPGM);
    words_to_bytes(&words)
}

struct Memory<'a>(&'a HashMap<u64, u32>);

impl Host for Memory<'_> {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        for (k, byte) in out.iter_mut().enumerate() {
            let at = addr + k as u64;
            *byte = (self.0.get(&(at & !3)).copied().unwrap_or(0) >> (8 * (at & 3))) as u8;
        }
        true
    }

    fn executes_images(&self) -> bool {
        true
    }
}

fn on_the_console(program: &Program, mem: &HashMap<u64, u32>) -> Vec<[u32; 4]> {
    let mut start = Wave::new(0);
    start.s[usize::from(EXEC)] = u32::MAX;
    for (lane, value) in start.v[0][..LANES].iter_mut().enumerate() {
        *value = lane as u32;
    }
    let mut host = Memory(mem);
    let mut machine = Machine::new(program, start, &mut host);
    machine.run().unwrap();
    (0..LANES)
        .map(|lane| std::array::from_fn(|k| machine.wave.v[k][lane]))
        .collect()
}

fn lowered(module: &simt::Module<'_>, mut mem: HashMap<u64, u32>) -> Vec<[u32; 4]> {
    simt::execute(module, LANES, &mut mem);
    (0..LANES)
        .map(|lane| {
            let at = u64::from(RAYS) + 128 * lane as u64 + u64::from(OUT);
            std::array::from_fn(|k| mem[&(at + 4 * k as u64)])
        })
        .collect()
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as u32
    }

    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }

    /// A float of either sign whose magnitude is in [2^lo, 2^(hi + 1)), subnormal below 2^-126.
    fn float(&mut self, lo: i32, hi: i32) -> f32 {
        let e = lo + self.below((hi - lo + 1) as u32) as i32;
        let (sign, m) = (self.next() & 0x8000_0000, self.next() & 0x7F_FFFF);
        let bits = if e >= -126 {
            ((e + 127) as u32) << 23 | m
        } else {
            (1 << 23 | m) >> (-126 - e)
        };
        f32::from_bits(sign | bits)
    }

    fn special(&mut self, x: f32) -> f32 {
        const SPECIAL: [f32; 9] = [
            0.0,
            -0.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            f32::MAX,
            -f32::MAX,
            1.0,
            -1.0,
        ];
        if self.below(4) == 0 {
            SPECIAL[self.below(9) as usize]
        } else {
            x
        }
    }
}

/// A normal f32 as the f16 it truncates to; one too large or too small for an f16 as infinity or 0.
fn half(x: f32) -> u32 {
    let bits = x.to_bits();
    let sign = bits >> 16 & 0x8000;
    let e = (bits >> 23 & 0xFF) as i32 - 127 + 15;
    match e {
        _ if x.is_nan() => 0x7E00,
        31.. => sign | 0x7C00,
        ..=0 => sign,
        _ => sign | (e as u32) << 10 | (bits >> 13 & 0x3FF),
    }
}

pub(super) fn options() -> ShaderOptions {
    ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [LANES as u32, 1, 1],
        target: Target {
            ray_nodes: RayNodes::Lowered,
            descriptors: Descriptors::Indexed,
            addresses: Addresses::Rebased,
            ..Target::default()
        },
        ..ShaderOptions::default()
    }
}

/// One round of rays and nodes, a pair a lane, for a test that runs `program` under another configuration.
pub(super) fn memory() -> HashMap<u64, u32> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut mem = HashMap::new();
    for l in 0..LANES {
        lane(&mut rng, &mut mem, l);
    }
    mem
}

/// A slab's difference or product never falls below 2^-126, where the lowering is not the interpreter's.
fn lane(rng: &mut Rng, mem: &mut HashMap<u64, u32>, lane: usize) -> u32 {
    let scene = rng.below(5);
    let kind = if scene == 4 {
        5
    } else {
        [0, 1, 2, 3, 4, 5, 5, 4, 5, 6][rng.below(10) as usize]
    };
    let (corner, dir) = match scene {
        1 => ((20, 30), (120, 126)),
        2 => ((10, 20), (-130, -120)),
        _ => ((-4, 3), (-6, 2)),
    };
    let value = |rng: &mut Rng, x: f32| if scene == 3 { rng.special(x) } else { x };
    let origin: [f32; 3] = std::array::from_fn(|_| rng.float(-4, 3));
    let mut dir: [f32; 3] = std::array::from_fn(|_| rng.float(dir.0, dir.1));
    let target: [f32; 3] = std::array::from_fn(|_| rng.float(-4, 3));
    let edges: [[f32; 3]; 2] = std::array::from_fn(|_| std::array::from_fn(|_| rng.float(-4, 1)));
    if kind < 4 && scene != 1 && scene != 2 {
        dir = std::array::from_fn(|c| target[c] - origin[c]);
    }
    let inv = dir.map(|d| 1.0 / d);
    let ahead = rng.float(-1, 3).abs();
    let mut tmax = if rng.below(8) == 0 {
        f32::INFINITY
    } else {
        rng.float(-2, 30).abs()
    };

    let mut words: [u32; 32] = std::array::from_fn(|_| rng.next());
    if kind < 4 {
        for w in &mut words[..15] {
            *w = rng.float(-4, 3).to_bits();
        }
        let around = [
            edges[0],
            edges[1],
            std::array::from_fn(|c| -edges[0][c] - edges[1][c]),
        ];
        for (j, &v) in CORNERS[kind as usize].iter().enumerate() {
            for c in 0..3 {
                words[3 * v + c] = (target[c] + around[j][c]).to_bits();
            }
        }
    } else {
        for w in &mut words[..4] {
            *w = if rng.below(5) == 0 {
                MISS
            } else {
                rng.next() >> 1
            };
        }
        for i in 0..4 {
            for c in 0..3 {
                let low = match i {
                    1 if scene == 4 => origin[c] + dir[c] * ahead - rng.float(-4, 1).abs(),
                    0 | 2 => origin[c] - rng.float(-4, 3).abs(),
                    _ => rng.float(corner.0, corner.1),
                };
                let high = low + rng.float(corner.0 - 2, corner.1).abs();
                let (low, high) = if scene != 4 && rng.below(8) == 0 {
                    (high, low)
                } else {
                    (low, high)
                };
                if kind == 5 {
                    words[4 + 6 * i + c] = low.to_bits();
                    words[4 + 6 * i + 3 + c] = high.to_bits();
                } else {
                    for (h, x) in [(0, low), (1, high)] {
                        let at = 16 + 12 * i + 6 * h + 2 * c;
                        words[at / 4] =
                            words[at / 4] & !(0xFFFF << (8 * (at % 4))) | half(x) << (8 * (at % 4));
                    }
                }
            }
        }
    }
    if scene == 4 {
        // The second child's entry distance rounded to nearest, less a step: what it is rounded
        // toward zero when the nearest was away from zero.
        let enter = (0..3)
            .map(|c| {
                let plane =
                    f32::from_bits(words[4 + 6 + 3 * usize::from(inv[c].is_sign_negative()) + c]);
                (plane - origin[c]) * inv[c]
            })
            .fold(f32::NAN, f32::max);
        if enter > 0.0 && enter.is_finite() {
            tmax = f32::from_bits(enter.to_bits() - 1);
        }
    }

    let node = NODES + 128 * lane as u32;
    let ray = [tmax]
        .into_iter()
        .chain(origin)
        .chain(dir)
        .chain(inv)
        .map(|x| value(rng, x).to_bits());
    for (k, w) in [node >> 6 << 3 | kind].into_iter().chain(ray).enumerate() {
        mem.insert(u64::from(RAYS) + 128 * lane as u64 + 4 * k as u64, w);
    }
    for (k, w) in words.into_iter().enumerate() {
        let w = if k < 4 && kind >= 4 {
            w
        } else {
            value(rng, f32::from_bits(w)).to_bits()
        };
        mem.insert(u64::from(node) + 4 * k as u64, w);
    }
    kind
}

#[test]
fn lowered_ray_nodes_write_the_interpreters_words() {
    let code = program();
    let words = translate_gfx10_to_spirv(&code, &options()).unwrap().words;
    let program = Program::new(&code, false).unwrap();
    let module = simt::prepare(&words);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut hits = HashMap::<u32, usize>::new();
    for round in 0..64 {
        let mut mem = HashMap::new();
        let kinds: Vec<u32> = (0..LANES).map(|l| lane(&mut rng, &mut mem, l)).collect();
        let want = on_the_console(&program, &mem);
        let got = lowered(&module, mem);
        for (l, kind) in kinds.into_iter().enumerate() {
            assert_eq!(got[l], want[l], "round {round}, lane {l}, kind {kind}");
            if want[l][0] != MISS && want[l][0] >> 23 & 0xFF != 0xFF {
                *hits.entry(kind).or_default() += 1;
            }
        }
    }
    for kind in 0..6 {
        assert!(hits.get(&kind).copied().unwrap_or(0) >= 10, "{hits:?}");
    }
}

#[test]
fn lowered_box32_hits_where_a_slab_product_rounds_down_to_tmax() {
    const CHILD: u32 = 0x0000_0105;
    const OPEN: f32 = 1e30;
    let slabs = [
        (0x3f80_0001, 0x3fc0_0000, 0x3fc0_0001),
        (0x3f80_0800, 0x3f80_0c00, 0x3f80_1400),
    ];
    let code = program();
    let words = translate_gfx10_to_spirv(&code, &options()).unwrap().words;
    let mut mem = HashMap::new();
    let mut hit = Vec::new();
    for lane in 0..LANES {
        let (plane, inv, product) = slabs[lane / 2 % 2];
        let (plane, inv) = (f32::from_bits(plane), f32::from_bits(inv));
        assert!(f64::from(plane) * f64::from(inv) > f64::from(f32::from_bits(product)));
        assert_eq!((plane * inv).to_bits(), product + 1);
        hit.push(lane % 2 == 0);
        let tmax = f32::from_bits(product - (lane % 2) as u32);
        let node = NODES + 128 * lane as u32;
        let ray = [tmax, 0.0, 0.0, 0.0, 1.0 / inv, 1.0, 1.0, inv, 1.0, 1.0];
        for (k, w) in [node >> 6 << 3 | 5]
            .into_iter()
            .chain(ray.map(f32::to_bits))
            .enumerate()
        {
            mem.insert(u64::from(RAYS) + 128 * lane as u64 + 4 * k as u64, w);
        }
        let corners = [plane, -OPEN, -OPEN, OPEN, OPEN, OPEN];
        for (k, w) in [CHILD, MISS, MISS, MISS]
            .into_iter()
            .chain(corners.map(f32::to_bits))
            .chain([0; 22])
            .enumerate()
        {
            mem.insert(u64::from(node) + 4 * k as u64, w);
        }
    }
    let want = on_the_console(&Program::new(&code, false).unwrap(), &mem);
    let got = lowered(&simt::prepare(&words), mem);
    for (l, hit) in hit.into_iter().enumerate() {
        let first = if hit { CHILD } else { MISS };
        assert_eq!(want[l], [first, MISS, MISS, MISS], "lane {l}");
        assert_eq!(got[l], want[l], "lane {l}");
    }
}

/// The harness has no function to call: the intersection, its loop over a box's children
/// included, is written into the entry function, and validates there as it does in its own.
#[test]
fn lowered_ray_nodes_validate_inline_in_the_harness() {
    // image_bvh64_intersect_ray v[0:3], v[4:15], s[8:11], then image_bvh_intersect_ray v[0:3], v[4:14].
    for intersect in [0xF19C_8F01, 0xF198_8F01] {
        let code = words_to_bytes(&[intersect, 0x0002_0004, S_ENDPGM]);
        let called = ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target {
                ray_nodes: RayNodes::Lowered,
                ..Target::default()
            },
            ..ShaderOptions::default()
        };
        let inline = ShaderOptions {
            harness: Some(Mode::default()),
            ..called.clone()
        };
        for (options, functions) in [(called, 2), (inline, 1)] {
            let compiled = translate_gfx10_to_spirv(&code, &options).unwrap();
            let count = spirv_insts(&compiled.words)
                .iter()
                .filter(|i| i.0 == OP_FUNCTION)
                .count();
            assert_eq!(count, functions, "{:?}", options.harness);
            assert_spirv_valid(&compiled.as_bytes());
        }
    }
}

#[test]
fn lowered_ray_nodes_vectorizes_node_loads_into_aligned_uvec4() {
    use super::{
        MEM_ACCESS_ALIGNED, OP_FUNCTION_END, OP_LOAD, OP_NAME, OP_STORE, OP_TYPE_INT,
        OP_TYPE_VECTOR, OP_VARIABLE, SC_FUNCTION,
    };
    let code = words_to_bytes(&[0xF19C_8F01, 0x0002_0004, S_ENDPGM]);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        target: Target {
            ray_nodes: RayNodes::Lowered,
            descriptors: Descriptors::Indexed,
            addresses: Addresses::Rebased,
            ..Target::default()
        },
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let insts = spirv_insts(&compiled.words);
    let u32_ty = insts
        .iter()
        .find_map(|&(op, a)| (op == OP_TYPE_INT && a.len() == 3 && a[1] == 32 && a[2] == 0).then_some(a[0]))
        .expect("u32 type present");
    let uvec4_ty = insts
        .iter()
        .find_map(|&(op, a)| {
            (op == OP_TYPE_VECTOR && a.len() == 3 && a[1] == u32_ty && a[2] == 4).then_some(a[0])
        })
        .expect("uvec4 type present");
    let helper_id = insts
        .iter()
        .find_map(|&(op, a)| {
            if op != OP_NAME || a.len() < 2 {
                return None;
            }
            let bytes: Vec<u8> = a[1..]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .take_while(|&b| b != 0)
                .collect();
            (bytes == b"ray_nodes_intersect").then_some(a[0])
        })
        .expect("ray_nodes_intersect helper present");
    let mut in_fn = false;
    let mut uvec4_aligned16_loads = 0usize;
    let mut scalar_aligned_loads = 0usize;
    let mut function_vars = 0usize;
    let mut stores = 0usize;
    for &(op, a) in &insts {
        if op == OP_FUNCTION && a[1] == helper_id {
            in_fn = true;
        } else if in_fn && op == OP_FUNCTION_END {
            break;
        } else if in_fn && op == OP_VARIABLE && a.get(2) == Some(&SC_FUNCTION) {
            function_vars += 1;
        } else if in_fn && op == OP_STORE {
            stores += 1;
        } else if in_fn && op == OP_LOAD {
            let aligned_16 = a.get(3) == Some(&MEM_ACCESS_ALIGNED) && a.get(4) == Some(&16);
            if a[0] == uvec4_ty && aligned_16 {
                uvec4_aligned16_loads += 1;
            } else if a[0] == u32_ty && a.get(3) == Some(&MEM_ACCESS_ALIGNED) {
                scalar_aligned_loads += 1;
            }
        }
    }
    assert_eq!(
        uvec4_aligned16_loads, 11,
        "expected 4+3+4 vectorized uvec4 Aligned 16 node loads"
    );
    assert_eq!(
        scalar_aligned_loads, 0,
        "expected zero scalar PhysicalStorageBuffer node loads inside ray_nodes_intersect"
    );
    assert_eq!(
        function_vars, 0,
        "expected zero Function OpVariables inside ray_nodes_intersect"
    );
    assert_eq!(
        stores, 0,
        "expected zero OpStores inside ray_nodes_intersect"
    );
}
