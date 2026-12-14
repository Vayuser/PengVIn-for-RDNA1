use std::collections::{BTreeMap, BTreeSet};

use pengvin_gpu::host_rt::bvh_cache::{
    BlasCache, BlasHandle, BlasKey, LookupResult, RetireReason, header_fingerprint,
};
use pengvin_gpu::host_rt::console_blas::{GeometryTriangles, extract_triangles_at};
use pengvin_gpu::host_rt::console_tlas::{
    ConsoleInstanceLeaf, ConsoleTlasHeader, IDENTITY_TRANSFORM_3X4, NeutralizeReason,
    extract_instances,
};
use pengvin_gpu::host_rt::instance_filter::sanitize_instances;
use pengvin_gpu::vk::ffi::VkAccelerationStructureInstanceKHR;

const TLAS_VA: u64 = 0x1_5ecf_e300;
const BLAS_X: u64 = 0x1_6000_0000;
const BLAS_Y: u64 = 0x1_6000_4000;
const FIRST_BDA: u64 = 0x7f00_0000;

#[derive(Default)]
struct Guest(BTreeMap<u64, Vec<u8>>);

impl Guest {
    fn read(&self, va: u64, out: &mut [u8]) -> bool {
        let Some((&base, bytes)) = self.0.range(..=va).next_back() else {
            return false;
        };
        let off = (va - base) as usize;
        match bytes.get(off..off + out.len()) {
            Some(src) => {
                out.copy_from_slice(src);
                true
            }
            None => false,
        }
    }

    fn bytes(&self, va: u64, len: usize) -> Option<Vec<u8>> {
        let mut out = vec![0; len];
        self.read(va, &mut out).then_some(out)
    }
}

fn put(b: &mut [u8], at: usize, w: u32) {
    b[at..at + 4].copy_from_slice(&w.to_le_bytes());
}

fn putf(b: &mut [u8], at: usize, f: f32) {
    put(b, at, f.to_bits());
}

fn blas(leaves: u32, z: f32, geometry: u32, opaque: bool) -> Vec<u8> {
    assert!(leaves <= 2, "two pair leaves fill the root's four slots");
    let units = 3 + leaves as usize;
    let mut b = vec![0u8; 64 * units];
    put(&mut b, 0x00, 0x8000_0006);
    put(&mut b, 0x04, units as u32 - 1);
    put(&mut b, 0x0c, leaves);
    putf(&mut b, 0x24, z);
    put(&mut b, 0x30, (1 << 3) | 5);
    put(&mut b, 0x34, 3 * 64);
    put(&mut b, 0x3c, 0x007f_7f7f);
    let mut slots = [u32::MAX; 4];
    for k in 0..leaves {
        let unit = 3 + k;
        slots[2 * k as usize] = unit << 3;
        slots[2 * k as usize + 1] = (unit << 3) | 1;
        let at = 64 * unit as usize;
        let x0 = k as f32 * 2.0;
        for (v, [x, y]) in [[x0, 0.0], [x0 + 1.0, 0.0], [x0, 1.0], [x0 + 1.0, 1.0]]
            .into_iter()
            .enumerate()
        {
            putf(&mut b, at + 12 * v, x);
            putf(&mut b, at + 12 * v + 4, y);
            putf(&mut b, at + 12 * v + 8, z);
        }
        put(
            &mut b,
            at + 0x30,
            (geometry << 8) | 0x80 | u32::from(opaque),
        );
        put(&mut b, at + 0x34, 2 * k);
        put(&mut b, at + 0x38, 2 * k + 1);
        put(&mut b, at + 0x3c, 0x0909);
    }
    for (k, s) in slots.into_iter().enumerate() {
        put(&mut b, 64 + 4 * k, s);
    }
    b
}

struct Leaf {
    id: u32,
    blas: u64,
    inv_linear: [[f32; 3]; 3],
    inv_translation: [f32; 3],
    translation_only: bool,
}

const I3: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn tlas(leaves: &[Leaf]) -> Vec<u8> {
    let first = 128usize;
    let mut b = vec![0u8; first + 128 * leaves.len()];
    put(&mut b, 0x00, 6);
    let last_unit = (b.len() / 64) as u32 - 1;
    put(&mut b, 0x04, last_unit);
    put(&mut b, 0x0c, leaves.len() as u32);
    put(&mut b, 0x34, first as u32);
    put(&mut b, 0x3c, 0x007f_7f7f);
    for (k, l) in leaves.iter().enumerate() {
        let at = first + 128 * k;
        put(&mut b, at + 0x30, 0xff00_0000 | l.id);
        put(&mut b, at + 0x34, 0x0400_0000 | k as u32);
        put(
            &mut b,
            at + 0x38,
            (1 << 3 | 5) | if l.translation_only { 0x8000_0000 } else { 0 },
        );
        put(&mut b, at + 0x3c, (l.blas >> 8) as u32);
        for (i, t) in l.inv_translation.into_iter().enumerate() {
            putf(&mut b, at + 0x40 + 4 * i, t);
        }
        for (i, v) in l.inv_linear.iter().flatten().enumerate() {
            putf(&mut b, at + 0x4c + 4 * i, *v);
        }
        put(&mut b, at + 0x70, k as u32);
    }
    b
}

#[derive(Debug, PartialEq)]
struct BlasBuild {
    key: BlasKey,
    replaced_stale: bool,
    handle: BlasHandle,
    geometries: Vec<GeometryTriangles>,
}

struct FramePlan {
    builds: Vec<BlasBuild>,
    reused: Vec<u64>,
    instances: Vec<VkAccelerationStructureInstanceKHR>,
    tlas_neutralized: Vec<(usize, NeutralizeReason)>,
}

struct Pipeline {
    cache: BlasCache<BlasHandle>,
    next_bda: u64,
}

impl Pipeline {
    fn new() -> Self {
        Self {
            cache: BlasCache::new(),
            next_bda: FIRST_BDA,
        }
    }

    fn frame(&mut self, guest: &Guest, serial: u64) -> FramePlan {
        let head = guest.bytes(TLAS_VA, 64).expect("TLAS header mapped");
        let header = ConsoleTlasHeader::parse(&head).expect("a TLAS header");
        let bytes = guest
            .bytes(TLAS_VA, header.total_bytes() as usize)
            .expect("TLAS mapped");

        let range = header.leaf_table_range().unwrap();
        let mut wanted = BTreeSet::new();
        let mut tlas_neutralized = Vec::new();
        for (k, leaf) in bytes[range].as_chunks::<128>().0.iter().enumerate() {
            let leaf = ConsoleInstanceLeaf::parse(leaf).unwrap();
            match leaf.to_vk_instance(|_| Some(1)).1 {
                None => {
                    wanted.insert(leaf.blas_base_va());
                }
                Some(reason) => tlas_neutralized.push((k, reason)),
            }
        }

        let mut builds = Vec::new();
        let mut reused = Vec::new();
        let mut map = BTreeMap::new();
        for va in wanted {
            let head = guest.bytes(va, 64).expect("BLAS header mapped");
            let len = (u64::from(u32::from_le_bytes(head[4..8].try_into().unwrap())) + 1) * 64;
            let key = BlasKey::new(va, len, header_fingerprint(&head));
            match self.cache.lookup_or_plan(key, serial) {
                LookupResult::Hit { handle, .. } => {
                    map.insert(va, handle.0);
                    reused.push(va);
                }
                LookupResult::Build {
                    key,
                    replaced_stale,
                } => {
                    let decoded =
                        extract_triangles_at(va, |at, out| guest.read(at, out)).expect("a BLAS");
                    let handle = BlasHandle(self.next_bda);
                    self.next_bda += 0x1000;
                    self.cache.insert(key, handle, serial).unwrap();
                    map.insert(va, handle.0);
                    builds.push(BlasBuild {
                        key,
                        replaced_stale,
                        handle,
                        geometries: decoded.geometries,
                    });
                }
                LookupResult::Invalid(reason) => panic!("{reason:?}"),
            }
        }

        let extracted = extract_instances(&bytes, |va| map.get(&va).copied()).unwrap();
        let mut instances = extracted.instances;
        let before: Vec<_> = instances.iter().map(view).collect();
        let filtered = sanitize_instances(&mut instances);
        assert_eq!(
            filtered.filtered(),
            0,
            "the TLAS decoder left an instance the filter rejects"
        );
        assert_eq!(instances.iter().map(view).collect::<Vec<_>>(), before);
        assert_eq!(
            extracted.stats.singular_transform,
            tlas_neutralized
                .iter()
                .filter(|(_, r)| *r == NeutralizeReason::SingularTransform)
                .count()
        );
        FramePlan {
            builds,
            reused,
            instances,
            tlas_neutralized,
        }
    }
}

type InstanceView = ([[f32; 4]; 3], u32, u32, u64);

fn view(i: &VkAccelerationStructureInstanceKHR) -> InstanceView {
    (
        i.transform.matrix,
        i.instanceCustomIndexAndMask,
        i.instanceShaderBindingTableRecordOffsetAndFlags,
        i.accelerationStructureReference,
    )
}

fn quads(z: f32, leaves: u32) -> (Vec<[f32; 3]>, Vec<u32>, Vec<u32>) {
    let mut vertices = Vec::new();
    for k in 0..leaves {
        let x0 = k as f32 * 2.0;
        let (v0, v1, v2, v3) = (
            [x0, 0.0, z],
            [x0 + 1.0, 0.0, z],
            [x0, 1.0, z],
            [x0 + 1.0, 1.0, z],
        );
        vertices.extend([v0, v1, v2, v1, v3, v2]);
    }
    let n = vertices.len() as u32;
    (vertices, (0..n).collect(), (0..2 * leaves).collect())
}

fn snapshot(y: Vec<u8>, x: Vec<u8>) -> Guest {
    let leaves = [
        Leaf {
            id: 10,
            blas: BLAS_X,
            inv_linear: I3,
            inv_translation: [-5.0, 0.0, 0.0],
            translation_only: true,
        },
        Leaf {
            id: 11,
            blas: BLAS_Y,
            inv_linear: I3,
            inv_translation: [0.0; 3],
            translation_only: false,
        },
        Leaf {
            id: 12,
            blas: BLAS_X,
            inv_linear: [[0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 0.5]],
            inv_translation: [0.0, 0.0, -5.0],
            translation_only: false,
        },
        // D: Y under a singular world-to-object matrix (VUID-03799 if passed on).
        Leaf {
            id: 13,
            blas: BLAS_Y,
            inv_linear: [[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            inv_translation: [0.0; 3],
            translation_only: false,
        },
    ];
    let mut g = Guest::default();
    g.0.insert(TLAS_VA, tlas(&leaves));
    g.0.insert(BLAS_X, x);
    g.0.insert(BLAS_Y, y);
    g
}

fn expected_instances(x: u64, y: u64) -> Vec<InstanceView> {
    let id = |n: u32| 0xff00_0000 | n;
    vec![
        (
            [
                [1.0, 0.0, 0.0, 5.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ],
            id(10),
            0x0400_0000,
            x,
        ),
        (IDENTITY_TRANSFORM_3X4, id(11), 0x0400_0001, y),
        (
            [
                [2.0, 0.0, 0.0, 0.0],
                [0.0, 2.0, 0.0, 0.0],
                [0.0, 0.0, 2.0, 10.0],
            ],
            id(12),
            0x0400_0002,
            x,
        ),
        (IDENTITY_TRANSFORM_3X4, 13, 0x0400_0003, 0),
    ]
}

#[test]
fn four_frames_build_each_blas_once_until_its_memory_or_header_changes() {
    let mut p = Pipeline::new();
    let x = blas(2, 1.0, 1, true);
    let y = blas(1, 3.0, 0, false);
    let key_x = BlasKey::new(BLAS_X, x.len() as u64, header_fingerprint(&x[..64]));
    let key_y = BlasKey::new(BLAS_Y, y.len() as u64, header_fingerprint(&y[..64]));
    let mut guest = snapshot(y, x);

    let f1 = p.frame(&guest, 1);
    let (bda_x, bda_y) = (FIRST_BDA, FIRST_BDA + 0x1000);
    assert_eq!(
        f1.builds
            .iter()
            .map(|b| (b.key, b.replaced_stale, b.handle))
            .collect::<Vec<_>>(),
        [
            (key_x, false, BlasHandle(bda_x)),
            (key_y, false, BlasHandle(bda_y))
        ]
    );
    assert!(f1.reused.is_empty());
    let gx = &f1.builds[0].geometries;
    assert_eq!(gx.len(), 2);
    assert_eq!(gx[0].triangle_count(), 0);
    let (v, i, prims) = quads(1.0, 2);
    assert_eq!(
        (
            &gx[1].vertices,
            &gx[1].indices,
            &gx[1].primitive_indices,
            gx[1].opaque(),
            gx[1].max_vertex()
        ),
        (&v, &i, &prims, true, 11)
    );
    let gy = &f1.builds[1].geometries;
    let (v, i, prims) = quads(3.0, 1);
    assert_eq!(gy.len(), 1);
    assert_eq!(
        (
            &gy[0].vertices,
            &gy[0].indices,
            &gy[0].primitive_indices,
            gy[0].opaque()
        ),
        (&v, &i, &prims, false)
    );
    let vk = gy[0].to_vk_triangles(0xa000, 0xb000);
    assert_eq!((vk.vertexStride, vk.maxVertex), (12, 5));
    assert_eq!(
        f1.tlas_neutralized,
        [(3, NeutralizeReason::SingularTransform)]
    );
    assert_eq!(
        f1.instances.iter().map(view).collect::<Vec<_>>(),
        expected_instances(bda_x, bda_y)
    );

    let f2 = p.frame(&guest, 2);
    assert!(f2.builds.is_empty());
    assert_eq!(f2.reused, [BLAS_X, BLAS_Y]);
    assert_eq!(
        f2.instances.iter().map(view).collect::<Vec<_>>(),
        expected_instances(bda_x, bda_y)
    );
    let s = p.cache.stats();
    assert_eq!(
        (s.hits, s.misses, s.resident_count, s.pending_retire_count),
        (2, 2, 2, 0)
    );

    assert_eq!(p.cache.invalidate_va_range(BLAS_Y + 0x80, 0x40), 1);
    assert!(p.cache.contains_va(BLAS_X) && !p.cache.contains_va(BLAS_Y));
    assert!(p.cache.collect_retired(1).is_empty());
    let gone = p.cache.collect_retired(2);
    assert_eq!(
        gone.iter()
            .map(|r| (r.key, r.handle, r.last_used_serial, r.reason))
            .collect::<Vec<_>>(),
        [(key_y, BlasHandle(bda_y), 2, RetireReason::VaInvalidated)]
    );

    let y3 = blas(2, 4.0, 0, false);
    let key_y3 = BlasKey::new(BLAS_Y, y3.len() as u64, header_fingerprint(&y3[..64]));
    guest.0.insert(BLAS_Y, y3);
    let f3 = p.frame(&guest, 3);
    let bda_y3 = FIRST_BDA + 0x2000;
    assert_eq!(
        f3.builds
            .iter()
            .map(|b| (b.key, b.replaced_stale, b.handle))
            .collect::<Vec<_>>(),
        [(key_y3, false, BlasHandle(bda_y3))]
    );
    assert_eq!(f3.builds[0].geometries[0].primitive_indices, [0, 1, 2, 3]);
    assert_eq!(f3.reused, [BLAS_X]);
    assert_eq!(
        f3.instances.iter().map(view).collect::<Vec<_>>(),
        expected_instances(bda_x, bda_y3)
    );

    let mut x4 = guest.0[&BLAS_X].clone();
    putf(&mut x4, 0x10, -1.0);
    let key_x4 = BlasKey::new(BLAS_X, x4.len() as u64, header_fingerprint(&x4[..64]));
    guest.0.insert(BLAS_X, x4);
    let f4 = p.frame(&guest, 4);
    let bda_x4 = FIRST_BDA + 0x3000;
    assert_eq!(
        f4.builds
            .iter()
            .map(|b| (b.key, b.replaced_stale, b.handle))
            .collect::<Vec<_>>(),
        [(key_x4, true, BlasHandle(bda_x4))]
    );
    assert_eq!(f4.reused, [BLAS_Y]);
    assert_eq!(
        f4.instances.iter().map(view).collect::<Vec<_>>(),
        expected_instances(bda_x4, bda_y3)
    );
    assert!(p.cache.collect_retired(2).is_empty());
    let gone = p.cache.collect_retired(3);
    assert_eq!(
        gone.iter()
            .map(|r| (r.key, r.handle, r.last_used_serial, r.reason))
            .collect::<Vec<_>>(),
        [(key_x, BlasHandle(bda_x), 3, RetireReason::Replaced)]
    );

    let s = p.cache.stats();
    assert_eq!(
        (
            s.hits,
            s.misses,
            s.rebuilds,
            s.invalidations,
            s.resident_count,
            s.pending_retire_count,
            s.retired_collected
        ),
        (4, 3, 1, 1, 2, 0, 2)
    );
}

#[test]
fn a_neutralized_instance_needs_no_blas_not_even_an_unmapped_one() {
    let mut p = Pipeline::new();
    let mut guest = Guest::default();
    let one = [Leaf {
        id: 7,
        blas: BLAS_Y,
        inv_linear: [[0.0; 3]; 3],
        inv_translation: [0.0; 3],
        translation_only: false,
    }];
    guest.0.insert(TLAS_VA, tlas(&one));
    let f = p.frame(&guest, 1);
    assert!(f.builds.is_empty() && f.reused.is_empty());
    assert_eq!(
        f.tlas_neutralized,
        [(0, NeutralizeReason::SingularTransform)]
    );
    assert_eq!(
        f.instances.iter().map(view).collect::<Vec<_>>(),
        [(IDENTITY_TRANSFORM_3X4, 7, 0x0400_0000, 0)]
    );
    assert!(p.cache.is_empty());
}
