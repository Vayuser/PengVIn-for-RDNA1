use std::mem::{offset_of, size_of};

use pengvin_gpu::host_rt::console_blas::{self, NodeKind, node_offset};
use pengvin_gpu::host_rt::console_tlas::{ConsoleTlasError, ConsoleTlasHeader};

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BvhNodeKind {
    Triangle0 = 0,
    Triangle1 = 1,
    Triangle2 = 2,
    Triangle3 = 3,
    Box16 = 4,
    Box32 = 5,
    Instance = 6,
    Procedural = 7,
}

impl BvhNodeKind {
    const fn from_bits(bits: u32) -> Self {
        match bits & 7 {
            0 => Self::Triangle0,
            1 => Self::Triangle1,
            2 => Self::Triangle2,
            3 => Self::Triangle3,
            4 => Self::Box16,
            5 => Self::Box32,
            6 => Self::Instance,
            _ => Self::Procedural,
        }
    }
}

/// Mask stripping software traversal stack sort bits `[31:29]` (`v_and_b32 ..., 0x1fffffff`).
const BVH_NODE_PTR_MASK: u32 = 0x1fff_ffff;

/// Encoded console BVH64 node pointer: `(((byte_offset >> 6) << 3) & 0x1ffffff8) | kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BvhNodePtr(u32);

impl BvhNodePtr {
    const fn from_byte_offset(byte_offset: u32, kind: BvhNodeKind) -> Self {
        debug_assert!(byte_offset & 63 == 0);
        Self(((byte_offset >> 3) & 0x1fff_fff8) | (kind as u32))
    }

    const fn kind(self) -> BvhNodeKind {
        BvhNodeKind::from_bits(self.0)
    }

    const fn unit_64b(self) -> u32 {
        (self.0 & BVH_NODE_PTR_MASK) >> 3
    }

    const fn byte_offset(self) -> u64 {
        (self.unit_64b() as u64) << 6
    }

    /// 64-bit pointer passed to RDNA2 `image_bvh64_intersect_ray` when descriptor base == 0:
    /// `((base_va >> 8) << 5) + node_ptr == (base_va >> 3) + node_ptr` (`cfd143c2` `+0x8518`).
    const fn bvh64_hw_address(self, base_va: u64) -> u64 {
        debug_assert!(base_va & 0xff == 0);
        ((base_va >> 8) << 5) + ((self.0 & BVH_NODE_PTR_MASK) as u64)
    }
}

const fn align_up_u32(value: u32, align: u32) -> u32 {
    (value + (align - 1)) & !(align - 1)
}

const fn align_up_u64(value: u64, align: u64) -> u64 {
    (value + (align - 1)) & !(align - 1)
}

/// Scratch sub-allocations in 32-bit dword units computed by `0x18000e4c0` (`ScratchLayoutCalculator`)
/// and copied into `BuildPlan + 0x30..0x67`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScratchLayoutDwords {
    /// `plan + 0x30`: 24-byte AABB array (`max(3, 2 * n)` entries * 6 dwords).
    aabb_array: u32,
    /// `plan + 0x34` / `+0x38` / `+0x3c`: aliased metadata / Morton codes / atomic counters.
    counters_and_morton: u32,
    /// `plan + 0x40`: sorted leaf index buffer (`align_up(n, 2048)` dwords).
    sorted_indices: u32,
    /// `plan + 0x44` / `+0x48`: binary BVH nodes (and BLAS non-updatable scratch leaf staging).
    binary_nodes: u32,
    /// `plan + 0x50`: 24-byte scene centroid AABB (padded to 16 dwords = 64 bytes).
    centroid_aabb: u32,
    /// `plan + 0x58`: total scratch dwords.
    total_dwords: u32,
    /// `plan + 0x60`: max element / leaf budget `n`.
    max_elements: u32,
    /// `plan + 0x64`: parent table dword entry count (`leaf_units + internal_units + 2`).
    parent_table_entries: u32,
}

impl ScratchLayoutDwords {
    /// Matches `0x18000e4c0` for standard builds (`apex_resolution = 0`, `morton64 = false`).
    const fn compute(
        is_tlas: bool,
        allow_box16: bool,
        allow_update: bool,
        morton64: bool,
        max_elements: u32,
    ) -> Self {
        let leaf_unit_mult = if is_tlas { 2 } else { 1 };
        let leaf_units = leaf_unit_mult * max_elements;
        let internal_nodes = if max_elements == 0 {
            0
        } else if max_elements > 2 {
            max_elements - 1
        } else {
            1
        };
        let internal_unit_mult = if allow_box16 { 1 } else { 2 };
        let internal_units = internal_unit_mult * internal_nodes;
        let parent_table_entries = leaf_units + internal_units + 2;

        let counters_and_morton = 0x40u32;

        let padded_n = align_up_u32(max_elements, 2048);
        let morton_words = (if morton64 { 2 } else { 1 }) * padded_n;
        let visit_words = internal_nodes + 1;
        let region_a = if morton_words > visit_words {
            morton_words
        } else {
            visit_words
        };
        let aabb_array = align_up_u32(counters_and_morton + region_a, 4);

        let aabb_entries = if 2 * max_elements > 3 {
            2 * max_elements
        } else {
            3
        };
        let centroid_aabb = aabb_array + aabb_entries * 6;
        let binary_nodes = centroid_aabb + 16;

        let binary_or_leaf_dwords = if !is_tlas && !allow_update {
            leaf_units * 16
        } else {
            3 * (max_elements + internal_nodes)
        };
        let sorted_indices = binary_nodes + binary_or_leaf_dwords;
        let total_dwords = sorted_indices + padded_n;

        Self {
            aabb_array,
            counters_and_morton,
            sorted_indices,
            binary_nodes,
            centroid_aabb,
            total_dwords,
            max_elements,
            parent_table_entries,
        }
    }
}

/// Destination BVH memory layout computed by `0x18000cc00` (`0x18000d0a8..0x18000d451`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DestBvhLayout {
    dest_va: u64,
    parent_table_offset: u32,
    parent_table_entries: u32,
    first_node_offset: u32,
    /// `u0` of `04f4b082 / LoadInstances` (`BuildPlan + 0x70`).
    /// For EVERY TLAS (`is_tlas == true`), bit 3 of `BuildPlan.flags` is 0, so `LoadInstances`
    /// writes its 128-byte instance leaves directly into `dest_va + first_node_offset`.
    load_instances_u0_va: u64,
    /// `s46` in `8a2e5f1a / ConstructBVH4` (`+0x0134..0x0174`): byte offset where internal Box32/Box16
    /// nodes begin after `num_leaves` leaves.
    internal_nodes_offset: u32,
}

impl DestBvhLayout {
    const fn compute_tlas(dest_va: u64, num_instances: u32, allow_box16: bool) -> Self {
        let scratch = ScratchLayoutDwords::compute(true, allow_box16, false, false, num_instances);
        let parent_table_offset = size_of::<ConsoleBvhHeader>() as u32; // 0x40
        let first_node_offset =
            align_up_u32(parent_table_offset + 4 * scratch.parent_table_entries, 128);
        let internal_nodes_offset = align_up_u32(first_node_offset + num_instances * 128, 128);
        Self {
            dest_va,
            parent_table_offset,
            parent_table_entries: scratch.parent_table_entries,
            first_node_offset,
            load_instances_u0_va: dest_va + first_node_offset as u64,
            internal_nodes_offset,
        }
    }

    const fn instance_leaf_offset(&self, instance_slot: u32) -> u32 {
        self.first_node_offset + instance_slot * (size_of::<ConsoleInstanceLeaf>() as u32)
    }

    const fn instance_leaf_ptr(&self, instance_slot: u32) -> BvhNodePtr {
        BvhNodePtr::from_byte_offset(self.instance_leaf_offset(instance_slot), BvhNodeKind::Instance)
    }

    /// Parent-table byte offset for `node_ptr` (`cfd143c2` `+0x839c..0x83c8` and `ConstructBVH4` `+0x14c4`).
    const fn parent_entry_offset(&self, node_ptr: BvhNodePtr) -> u32 {
        let first_unit = self.first_node_offset >> 6;
        let idx = node_ptr.unit_64b() - first_unit;
        self.parent_table_offset + 4 * idx
    }
}

/// Header word 0 version bits (`44_InitHeaders`, `0x18000eef4` / `0x18000f14f`).
const BVH_HEADER_VERSION: u32 = 6;
/// Header word 0 bit 31: `0` = TLAS (128 B leaves), `1` = BLAS (64 B leaves).
const BVH_HEADER_FLAG_IS_BLAS: u32 = 0x8000_0000;
/// Header word 0 bit 24: cleared by `04_DecompressHeader` (`+0xbc`, `0xfeffffff`).
const BVH_HEADER_FLAG_COMPRESSED: u32 = 0x0100_0000;
/// Header word 0 bit 18: `ALLOW_UPDATE` flag on BLAS headers (`0x18000eee4..0x18000eef1`).
const BVH_HEADER_FLAG_ALLOW_UPDATE: u32 = 0x0004_0000;
/// Default `header[15]` (`+0x3c`) quantization word: 3x IEEE-754 exponent 127 = scale `(1, 1, 1)`.
const BVH_DEFAULT_QUANTIZATION_WORD: u32 = 0x007f_7f7f;

/// 64-byte console BVH header at `dest_va + 0x00..0x3f` (`44_InitHeaders`, `16_ConstructBVH4`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct ConsoleBvhHeader {
    /// `+0x00`: version (`6`) | `IS_BLAS` (bit 31) | `COMPRESSED` (bit 24) | apex/update flags.
    flags_and_version: u32,
    /// `+0x04`: index of the last occupied 64-byte unit; total size = `64 * (last_unit_64b + 1)`.
    last_unit_64b: u32,
    /// `+0x08`: reserved / partition metadata (`0` for standard builds).
    reserved_08: u32,
    /// `+0x0c`: active leaf count (written by `CopyCounters`, incremented by `SplitInstances`).
    num_leaves: u32,
    /// `+0x10..0x1b`: scene AABB minimum (`float3`), initialized to `+FLT_MAX`.
    aabb_min: [f32; 3],
    /// `+0x1c..0x27`: scene AABB maximum (`float3`), initialized to `-FLT_MAX`.
    aabb_max: [f32; 3],
    /// `+0x28`: internal node metadata (written by `ConstructBVH4` `+0x2194`).
    internal_meta: u32,
    /// `+0x2c`: byte offset of optional BLAS update table (`0` for TLAS).
    update_table_offset: u32,
    /// `+0x30` (48): root `BvhNodePtr` (`0xffffffff` if empty).
    root_node_ptr: u32,
    /// `+0x34` (52): byte offset of first node (`128`-aligned for TLAS, `64`-aligned for BLAS).
    first_node_offset: u32,
    /// `+0x38` (56): byte offset of 4-byte-per-64B-unit parent pointer table.
    parent_table_offset: u32,
    /// `+0x3c` (60): coordinate quantization word (bit 31 = quantized, bit 30 = origin shift,
    /// bits `[23:0]` = 3x 8-bit IEEE exponents; default `0x007f7f7f`).
    quantization_word: u32,
}
const _: () = assert!(size_of::<ConsoleBvhHeader>() == 64);
const _: () = assert!(offset_of!(ConsoleBvhHeader, last_unit_64b) == 0x04);
const _: () = assert!(offset_of!(ConsoleBvhHeader, num_leaves) == 0x0c);
const _: () = assert!(offset_of!(ConsoleBvhHeader, aabb_min) == 0x10);
const _: () = assert!(offset_of!(ConsoleBvhHeader, aabb_max) == 0x1c);
const _: () = assert!(offset_of!(ConsoleBvhHeader, root_node_ptr) == 0x30);
const _: () = assert!(offset_of!(ConsoleBvhHeader, first_node_offset) == 0x34);
const _: () = assert!(offset_of!(ConsoleBvhHeader, parent_table_offset) == 0x38);
const _: () = assert!(offset_of!(ConsoleBvhHeader, quantization_word) == 0x3c);

impl ConsoleBvhHeader {
    const fn is_blas(&self) -> bool {
        (self.flags_and_version & BVH_HEADER_FLAG_IS_BLAS) != 0
    }

    /// Total occupied byte size (`00_CopyAndCompactBVH` `+0x84`, `26_GetBVHCompactedSize` `+0x70`).
    const fn total_bytes(&self) -> u64 {
        (self.last_unit_64b as u64 + 1) * 64
    }

    /// Serialized byte size reported by `26_GetBVHCompactedSize` (`s14 == 2`, `+0xc4..0xe8`).
    const fn serialized_bytes(&self) -> u64 {
        let leaf_table_entries = if self.is_blas() { 0 } else { self.num_leaves };
        let prefix = align_up_u64(56 + 8 * (leaf_table_entries as u64), 256);
        prefix + self.total_bytes()
    }
}

/// 64-byte Box16 internal node (node kind `4`, 1 x 64 B unit).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConsoleBox16Node {
    /// `+0x00..0x0f`: 4 child `BvhNodePtr`s (`0xffffffff` if unused).
    children: [u32; 4],
    /// `+0x10..0x3f`: 4 x 6 IEEE-754 binary16 AABB bounds `[min_x, min_y, min_z, max_x, max_y, max_z]`.
    bounds_f16: [[u16; 6]; 4],
}
const _: () = assert!(size_of::<ConsoleBox16Node>() == 64);
const _: () = assert!(offset_of!(ConsoleBox16Node, bounds_f16) == 0x10);

/// 128-byte Box32 internal node (node kind `5`, 2 x 64 B units).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct ConsoleBox32Node {
    /// `+0x00..0x0f`: 4 child `BvhNodePtr`s (`0xffffffff` if unused).
    children: [u32; 4],
    /// `+0x10..0x6f`: 4 x 6 FP32 AABB bounds `[min_x, min_y, min_z, max_x, max_y, max_z]`.
    bounds_f32: [[f32; 6]; 4],
    /// `+0x70..0x7f`: 16 bytes trailing padding to 128 bytes.
    _pad: [u32; 4],
}
const _: () = assert!(size_of::<ConsoleBox32Node>() == 128);
const _: () = assert!(offset_of!(ConsoleBox32Node, bounds_f32) == 0x10);
const _: () = assert!(offset_of!(ConsoleBox32Node, _pad) == 0x70);

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct ConsoleInstanceLeaf {
    /// `+0x00..0x2f` (0..47): Object-to-World 3x4 row-major transform copied verbatim from input.
    object_to_world: [[f32; 4]; 3],
    /// `+0x30` (48): `InstanceID[23:0] | InstanceMask[31:24]`.
    instance_id_and_mask: u32,
    /// `+0x34` (52): `InstanceContributionToHitGroupIndex[23:0] | InstanceFlags[31:24]`.
    contribution_and_flags: u32,
    /// `+0x38` (56): `child_blas_root_ptr[29:0] | bit31(is_translation_only)`.
    /// Equal to `0x3fffffff` (in low 30 bits) when child BLAS is empty, `0` when inactive/null.
    child_root_and_flags: u32,
    /// `+0x3c` (60): `low32(effective_child_blas_va >> 8)`.
    child_blas_va_shr8: u32,
    /// `+0x40..0x4b` (64..75): World-to-Object translation `(inv_tx, inv_ty, inv_tz)`
    /// stored BEFORE the 3x3 linear block so translation-only instances skip `+0x4c..0x6f`.
    inv_translation: [f32; 3],
    /// `+0x4c..0x6f` (76..111): World-to-Object 3x3 row-major linear matrix.
    inv_linear_3x3: [[f32; 3]; 3],
    /// `+0x70` (112): `InstanceIndex` (`0..NumDescs-1`), read by `CommittedInstanceIndex()`.
    instance_index: u32,
    /// `+0x74` (116): `parent_node_ptr` written by `ConstructBVH4` (`+0x14b4`), read on stackless backtrack.
    parent_node_ptr: u32,
    /// `+0x78` (120): child BLAS `header[15]` quantization word (default `0x007f7f7f`).
    child_quantization_word: u32,
    /// `+0x7c` (124): unused / reserved.
    reserved_7c: u32,
}
const _: () = assert!(size_of::<ConsoleInstanceLeaf>() == 128);
const _: () = assert!(offset_of!(ConsoleInstanceLeaf, object_to_world) == 0x00);
const _: () = assert!(offset_of!(ConsoleInstanceLeaf, instance_id_and_mask) == 0x30);
const _: () = assert!(offset_of!(ConsoleInstanceLeaf, contribution_and_flags) == 0x34);
const _: () = assert!(offset_of!(ConsoleInstanceLeaf, child_root_and_flags) == 0x38);
const _: () = assert!(offset_of!(ConsoleInstanceLeaf, child_blas_va_shr8) == 0x3c);
const _: () = assert!(offset_of!(ConsoleInstanceLeaf, inv_translation) == 0x40);
const _: () = assert!(offset_of!(ConsoleInstanceLeaf, inv_linear_3x3) == 0x4c);
const _: () = assert!(offset_of!(ConsoleInstanceLeaf, instance_index) == 0x70);
const _: () = assert!(offset_of!(ConsoleInstanceLeaf, parent_node_ptr) == 0x74);
const _: () = assert!(offset_of!(ConsoleInstanceLeaf, child_quantization_word) == 0x78);
const _: () = assert!(offset_of!(ConsoleInstanceLeaf, reserved_7c) == 0x7c);

/// Bit 7 of `ConsoleTriangleLeaf.geometry_index_and_flags`: paired quad carries triangle 1 (`kind 1`).
const TRIANGLE_LEAF_HAS_SECOND_TRIANGLE: u32 = 0x80;
/// Bit 0 of `ConsoleTriangleLeaf.geometry_index_and_flags`: `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE`.
const TRIANGLE_LEAF_FLAG_OPAQUE: u32 = 0x01;
/// Standard unpaired RDNA2 `TRIANGLE_ID` (`23_LoadTriangles` `+0x1bec`): `u = v1 (1)`, `v = v2 (2)`.
const TRIANGLE_ID_SINGLE_DEFAULT: u32 = 0x09;

/// 64-byte console BLAS Triangle Leaf node (node kinds `0` and `1`, 1 x 64 B unit).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct ConsoleTriangleLeaf {
    /// `+0x00..0x2f`: up to 4 vertices `(v0, v1, v2[, v3])` forming tri 0 `(v0, v1, v2)` and
    /// optional paired tri 1 `(v1, v3, v2)` sharing edge `(v1, v2)`.
    verts: [[f32; 3]; 4],
    /// `+0x30` (48): `(geometry_index << 8) | (geometry_flags & 0x7f) | (has_tri1 ? 0x80 : 0)`.
    geometry_index_and_flags: u32,
    /// `+0x34` (52): `PrimitiveIndex` for triangle 0 (`0xffffffff` if degenerate).
    prim_id_0: u32,
    /// `+0x38` (56): `PrimitiveIndex` for triangle 1 (`0xffffffff` if unpaired).
    prim_id_1: u32,
    /// `+0x3c` (60): RDNA2 HW `TRIANGLE_ID` (byte `k` holds barycentric permutation for kind `k`).
    /// `0` denotes an inactive/degenerate triangle leaf (or procedural AABB leaf).
    triangle_id: u32,
}
const _: () = assert!(size_of::<ConsoleTriangleLeaf>() == 64);
const _: () = assert!(offset_of!(ConsoleTriangleLeaf, geometry_index_and_flags) == 0x30);
const _: () = assert!(offset_of!(ConsoleTriangleLeaf, prim_id_0) == 0x34);
const _: () = assert!(offset_of!(ConsoleTriangleLeaf, prim_id_1) == 0x38);
const _: () = assert!(offset_of!(ConsoleTriangleLeaf, triangle_id) == 0x3c);

impl ConsoleTriangleLeaf {
    const fn geometry_index(&self) -> u32 {
        self.geometry_index_and_flags >> 8
    }

    const fn geometry_flags(&self) -> u32 {
        self.geometry_index_and_flags & 0x7f
    }

    const fn is_opaque(&self) -> bool {
        (self.geometry_index_and_flags & TRIANGLE_LEAF_FLAG_OPAQUE) != 0
    }

    const fn has_second_triangle(&self) -> bool {
        (self.geometry_index_and_flags & TRIANGLE_LEAF_HAS_SECOND_TRIANGLE) != 0
    }

    /// Matches `cfd143c2` `+0x1230..0x1284` (`CommittedPrimitiveIndex()`):
    /// loads `+52` for kind `0` (or `>= 2`), `+56` for kind `1`.
    const fn primitive_index_for_kind(&self, kind: BvhNodeKind) -> u32 {
        match kind {
            BvhNodeKind::Triangle1 => self.prim_id_1,
            _ => self.prim_id_0,
        }
    }

    /// Extracts `(bary_u_slot, bary_v_slot)` from RDNA2 `TRIANGLE_ID` byte `kind` (`bvh.rs:202-204`).
    const fn barycentric_slots(&self, kind: BvhNodeKind) -> (u32, u32) {
        let lane = self.triangle_id >> (8 * (kind as u32));
        (lane & 3, (lane >> 2) & 3)
    }
}

/// 64-byte console BLAS Procedural AABB Leaf node (node kind `7`, `22_LoadProceduralGeometry`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct ConsoleProceduralLeaf {
    /// `+0x00..0x0f`: header words `[0, user_or_zero, 0xffffffff, 0xffffffff]`.
    head: [u32; 4],
    /// `+0x10..0x1b`: AABB minimum (`float3`).
    aabb_min: [f32; 3],
    /// `+0x1c..0x27`: AABB maximum (`float3`).
    aabb_max: [f32; 3],
    /// `+0x28..0x2f`: zeros.
    _pad: [u32; 2],
    /// `+0x30` (48): `(geometry_index << 8) | (geometry_flags & 0xff)`.
    geometry_index_and_flags: u32,
    /// `+0x34` (52): `PrimitiveIndex`.
    primitive_index: u32,
    /// `+0x38` (56): `0`.
    zero_38: u32,
    /// `+0x3c` (60): `0` (`ConstructBVH4` `+0x420` uses `leaf[+60] == 0` to assign kind `7`).
    zero_3c: u32,
}
const _: () = assert!(size_of::<ConsoleProceduralLeaf>() == 64);
const _: () = assert!(offset_of!(ConsoleProceduralLeaf, aabb_min) == 0x10);
const _: () = assert!(offset_of!(ConsoleProceduralLeaf, aabb_max) == 0x1c);
const _: () = assert!(offset_of!(ConsoleProceduralLeaf, geometry_index_and_flags) == 0x30);
const _: () = assert!(offset_of!(ConsoleProceduralLeaf, primitive_index) == 0x34);
const _: () = assert!(offset_of!(ConsoleProceduralLeaf, zero_3c) == 0x3c);

/// Evaluates `CommittedTriangleFrontFace()` exactly as `cfd143c2` (`+0x883c..0x8870`, `+0x12a4`):
/// `det > 0` gives `0xfe` (front), else `0xff` (back), XOR'd with `INSTANCE_FLAG_TRIANGLE_FRONT_COUNTERCLOCKWISE` (bit 1).
const fn console_front_face_code(det_positive: bool, instance_flags: u8) -> u32 {
    let base = if det_positive { 0xfe } else { 0xff };
    let ccw_bit = ((instance_flags >> 1) & 1) as u32;
    base ^ ccw_bit
}

#[test]
fn bvh64_node_pointer_encoding_and_hw_addressing() {
    for (ptr, kind, live, unit, bytes) in [
        (0x65, BvhNodeKind::Box32, NodeKind::Box32, 12, 0x300),
        (0x4000_000d, BvhNodeKind::Box32, NodeKind::Box32, 1, 64),
        (0x16, BvhNodeKind::Instance, NodeKind::Instance, 2, 0x80),
    ] {
        let p = BvhNodePtr(ptr);
        assert_eq!((p.kind(), p.unit_64b(), p.byte_offset()), (kind, unit, bytes), "{ptr:#x}");
        assert_eq!((NodeKind::of(ptr), node_offset(ptr)), (live, bytes), "the live reader decodes {ptr:#x}");
    }

    let inst0 = BvhNodePtr::from_byte_offset(0x80, BvhNodeKind::Instance);
    assert_eq!(inst0.0, 0x16);
    let tlas_va = 0xda1e5ca00u64;
    let hw = inst0.bvh64_hw_address(tlas_va);
    assert_eq!(hw & 7, BvhNodeKind::Instance as u64);
    assert_eq!((hw >> 3) << 6, tlas_va + 0x80);
}

fn tlas_header_bytes(h: &ConsoleBvhHeader) -> Vec<u8> {
    let mut bytes = vec![0u8; size_of::<ConsoleBvhHeader>()];
    let mut put = |at: usize, word: u32| bytes[at..at + 4].copy_from_slice(&word.to_le_bytes());
    put(0, h.flags_and_version);
    put(offset_of!(ConsoleBvhHeader, last_unit_64b), h.last_unit_64b);
    put(offset_of!(ConsoleBvhHeader, num_leaves), h.num_leaves);
    put(offset_of!(ConsoleBvhHeader, root_node_ptr), h.root_node_ptr);
    put(offset_of!(ConsoleBvhHeader, first_node_offset), h.first_node_offset);
    put(offset_of!(ConsoleBvhHeader, parent_table_offset), h.parent_table_offset);
    put(offset_of!(ConsoleBvhHeader, quantization_word), h.quantization_word);
    bytes
}

#[test]
fn tlas_destination_and_scratch_layout_match_builder_formulas() {
    for (count, dest_va, entries, first, internal) in [
        (1, 0xda1e57700, 6, 0x80, 0x100),
        (3, 0xda1e5ca00, 12, 0x80, 0x200),
        (7, 0xda1e5cc00, 28, 0x100, 0x480),
    ] {
        let layout = DestBvhLayout::compute_tlas(dest_va, count, false);
        assert_eq!(layout.parent_table_offset, 0x40, "{count} instances");
        assert_eq!(layout.parent_table_entries, entries, "{count} instances");
        assert_eq!(layout.first_node_offset, first, "{count} instances");
        assert_eq!(layout.load_instances_u0_va, dest_va + u64::from(first), "{count} instances");
        assert_eq!(layout.internal_nodes_offset, internal, "{count} instances");
        let header = ConsoleBvhHeader {
            flags_and_version: BVH_HEADER_VERSION,
            last_unit_64b: (internal >> 6) + 1,
            reserved_08: 0,
            num_leaves: count,
            aabb_min: [0.0; 3],
            aabb_max: [0.0; 3],
            internal_meta: 0,
            update_table_offset: 0,
            root_node_ptr: BvhNodePtr::from_byte_offset(internal, BvhNodeKind::Box32).0,
            first_node_offset: first,
            parent_table_offset: layout.parent_table_offset,
            quantization_word: BVH_DEFAULT_QUANTIZATION_WORD,
        };
        let live = ConsoleTlasHeader::parse(&tlas_header_bytes(&header)).expect("the live reader takes the builder's header");
        assert_eq!(live.total_bytes(), header.total_bytes(), "{count} instances");
        assert_eq!(live.leaf_table_range(), Ok(first as usize..internal as usize), "{count} instances: the leaves end where the internal nodes begin");
    }

    let n1 = DestBvhLayout::compute_tlas(0xda1e57700, 1, false);
    assert_eq!(n1.instance_leaf_ptr(0).0, 0x16);
    assert_eq!(n1.parent_entry_offset(n1.instance_leaf_ptr(0)), 0x40);

    let n3 = DestBvhLayout::compute_tlas(0xda1e5ca00, 3, false);
    assert_eq!(n3.instance_leaf_offset(0), 0x80);
    assert_eq!(n3.instance_leaf_offset(1), 0x100);
    assert_eq!(n3.instance_leaf_offset(2), 0x180);
    let root_box32 = BvhNodePtr::from_byte_offset(n3.internal_nodes_offset, BvhNodeKind::Box32);
    assert_eq!(root_box32.0, 0x45);
    assert_eq!(n3.parent_entry_offset(root_box32), 0x58);

    let hdr = ConsoleBvhHeader {
        flags_and_version: BVH_HEADER_VERSION,
        last_unit_64b: (n3.internal_nodes_offset >> 6) + 1,
        reserved_08: 0,
        num_leaves: 3,
        aabb_min: [-10.0, -20.0, -30.0],
        aabb_max: [10.0, 20.0, 30.0],
        internal_meta: 1,
        update_table_offset: 0,
        root_node_ptr: root_box32.0,
        first_node_offset: n3.first_node_offset,
        parent_table_offset: n3.parent_table_offset,
        quantization_word: BVH_DEFAULT_QUANTIZATION_WORD,
    };
    assert!(!hdr.is_blas());
    assert_eq!(hdr.total_bytes(), 0x280);
    assert_eq!(hdr.serialized_bytes(), 256 + 0x280);

    let compressed_blas_flags =
        BVH_HEADER_VERSION | BVH_HEADER_FLAG_IS_BLAS | BVH_HEADER_FLAG_ALLOW_UPDATE | BVH_HEADER_FLAG_COMPRESSED;
    let rehydrated_flags = compressed_blas_flags & !BVH_HEADER_FLAG_COMPRESSED;
    let blas_hdr = ConsoleBvhHeader {
        flags_and_version: rehydrated_flags,
        ..hdr
    };
    assert!(blas_hdr.is_blas());
    assert_eq!(blas_hdr.flags_and_version & BVH_HEADER_FLAG_COMPRESSED, 0);
    assert_ne!(blas_hdr.flags_and_version & BVH_HEADER_FLAG_ALLOW_UPDATE, 0);
    assert_eq!(blas_hdr.serialized_bytes(), 256 + 0x280);
    assert!(
        matches!(ConsoleTlasHeader::parse(&tlas_header_bytes(&blas_hdr)), Err(ConsoleTlasError::NotATlas { .. })),
        "the live TLAS reader refuses a BLAS header"
    );
}

#[test]
fn triangle_leaf_and_cfd143c2_committed_getters_map_1_to_1() {
    let quad = ConsoleTriangleLeaf {
        verts: [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
        ],
        geometry_index_and_flags: (14 << 8) | TRIANGLE_LEAF_FLAG_OPAQUE | TRIANGLE_LEAF_HAS_SECOND_TRIANGLE,
        prim_id_0: 1001,
        prim_id_1: 1002,
        triangle_id: (0x09 << 8) | TRIANGLE_ID_SINGLE_DEFAULT,
    };
    assert_eq!(quad.geometry_index(), 14);
    assert_eq!(quad.geometry_flags(), TRIANGLE_LEAF_FLAG_OPAQUE);
    assert!(quad.is_opaque());
    assert!(quad.has_second_triangle());
    assert_eq!(quad.primitive_index_for_kind(BvhNodeKind::Triangle0), 1001);
    assert_eq!(quad.primitive_index_for_kind(BvhNodeKind::Triangle1), 1002);
    assert_eq!(quad.barycentric_slots(BvhNodeKind::Triangle0), (1, 2));
    assert_eq!(quad.barycentric_slots(BvhNodeKind::Triangle1), (1, 2));

    let mut bytes = [0u8; size_of::<ConsoleTriangleLeaf>()];
    let mut put = |at: usize, word: u32| bytes[at..at + 4].copy_from_slice(&word.to_le_bytes());
    for (k, v) in quad.verts.iter().flatten().enumerate() {
        put(4 * k, v.to_bits());
    }
    put(offset_of!(ConsoleTriangleLeaf, geometry_index_and_flags), quad.geometry_index_and_flags);
    put(offset_of!(ConsoleTriangleLeaf, prim_id_0), quad.prim_id_0);
    put(offset_of!(ConsoleTriangleLeaf, prim_id_1), quad.prim_id_1);
    put(offset_of!(ConsoleTriangleLeaf, triangle_id), quad.triangle_id);
    let live = console_blas::ConsoleTriangleLeaf::parse(&bytes).expect("a whole leaf");
    assert_eq!(live.verts, quad.verts);
    assert_eq!(
        (live.geometry_index(), live.geometry_flags(), live.has_second_triangle()),
        (quad.geometry_index(), quad.geometry_flags(), quad.has_second_triangle()),
        "the live reader takes the same fields at the same offsets"
    );
    assert_eq!((live.prim_id_0, live.prim_id_1, live.triangle_id), (quad.prim_id_0, quad.prim_id_1, quad.triangle_id));

    assert_eq!(console_front_face_code(true, 0x00), 0xfe);
    assert_eq!(console_front_face_code(false, 0x00), 0xff);
    assert_eq!(console_front_face_code(true, 0x02), 0xff);
    assert_eq!(console_front_face_code(false, 0x02), 0xfe);
}
