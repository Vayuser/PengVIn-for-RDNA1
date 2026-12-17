//! - 64 B header: word 0 is version 6 | `IS_BLAS` (bit 31) | `COMPRESSED` (bit 24), +0x30 root node pointer, +0x3c quantization word;
//! - node pointer bits 0-2 are the kind; the node is at `((ptr & 0x1fffffff) >> 3) * 64` from the base (bits 29-31: walks' stack bits);
//! - box nodes (kind 4: 64 B half-float bounds; kind 5: 128 B float bounds) hold four children in words 0-3, `0xffffffff` for none;
//! - triangle leaf (kinds 0, 1; 64 B): up to four vertices at +0x00..+0x2f; triangle 0 is `(v0, v1, v2)`, triangle 1 (bit 7 of +0x30) is `(v1, v3, v2)`;
//!   +0x30 `geometry index << 8 | flags`, +0x34/+0x38 the triangles' `PrimitiveIndex` (`0xffffffff` dropped), +0x3c `TRIANGLE_ID` (0 inactive);
//!   a kind-1 pointer is the only way a walk hits a pair's second triangle;
//! - procedural leaf: kind 7 (an AABB).

use std::collections::HashSet;

use crate::vk::ffi::{
    VK_FORMAT_R32G32B32_SFLOAT, VK_INDEX_TYPE_UINT32,
    VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_TRIANGLES_DATA_KHR,
    VkAccelerationStructureGeometryTrianglesDataKHR, VkDeviceAddress,
    VkDeviceOrHostAddressConstKHR,
};

pub const HEADER_SIZE: usize = 64;
pub const NODE_UNIT: usize = 64;
pub const HEADER_VERSION: u32 = 6;
pub const HEADER_VERSION_MASK: u32 = 0xff;
pub const HEADER_FLAG_IS_BLAS: u32 = 0x8000_0000;
/// Header word 0 bit 24: compressed (`04_DecompressHeader` clears it).
pub const HEADER_FLAG_COMPRESSED: u32 = 0x0100_0000;
pub const QUANTIZATION_FLAGS: u32 = 0xc000_0000;
pub const NODE_PTR_INVALID: u32 = u32::MAX;
/// Pointer bits that address a node; bits 29-31 are the walks' stack bits.
pub const NODE_PTR_MASK: u32 = 0x1fff_ffff;
pub const LEAF_HAS_SECOND_TRIANGLE: u32 = 0x80;
pub const LEAF_FLAG_OPAQUE: u32 = 0x01;
pub const PRIMITIVE_DROPPED: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleBlasError {
    TruncatedHeader { actual_bytes: usize },
    NotABlas { flags_and_version: u32 },
    UnsupportedVersion { version: u32 },
    Compressed { flags_and_version: u32 },
    Quantized { quantization_word: u32 },
    RootOutOfBounds {
        root_node_ptr: u32,
        actual_bytes: usize,
    },
    TruncatedLeaf { actual_bytes: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeKind {
    Triangle0,
    Triangle1,
    Triangle2,
    Triangle3,
    Box16,
    Box32,
    Instance,
    Procedural,
}

impl NodeKind {
    pub const fn of(ptr: u32) -> Self {
        match ptr & 7 {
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

    pub const fn bytes(self) -> usize {
        match self {
            Self::Box32 => 2 * NODE_UNIT,
            _ => NODE_UNIT,
        }
    }
}

pub const fn node_offset(ptr: u32) -> u64 {
    ((ptr & NODE_PTR_MASK) >> 3) as u64 * NODE_UNIT as u64
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn float(bytes: &[u8], at: usize) -> f32 {
    f32::from_bits(word(bytes, at))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConsoleBlasHeader {
    pub flags_and_version: u32,
    pub last_unit_64b: u32,
    pub num_leaves: u32,
    pub aabb_min: [f32; 3],
    pub aabb_max: [f32; 3],
    pub root_node_ptr: u32,
    pub first_node_offset: u32,
    pub parent_table_offset: u32,
    pub quantization_word: u32,
}

impl ConsoleBlasHeader {
    pub fn fields(bytes: &[u8]) -> Result<Self, ConsoleBlasError> {
        if bytes.len() < HEADER_SIZE {
            return Err(ConsoleBlasError::TruncatedHeader {
                actual_bytes: bytes.len(),
            });
        }
        let h = Self {
            flags_and_version: word(bytes, 0x00),
            last_unit_64b: word(bytes, 0x04),
            num_leaves: word(bytes, 0x0c),
            aabb_min: [float(bytes, 0x10), float(bytes, 0x14), float(bytes, 0x18)],
            aabb_max: [float(bytes, 0x1c), float(bytes, 0x20), float(bytes, 0x24)],
            root_node_ptr: word(bytes, 0x30),
            first_node_offset: word(bytes, 0x34),
            parent_table_offset: word(bytes, 0x38),
            quantization_word: word(bytes, 0x3c),
        };
        if h.flags_and_version & HEADER_FLAG_IS_BLAS == 0 {
            return Err(ConsoleBlasError::NotABlas {
                flags_and_version: h.flags_and_version,
            });
        }
        if h.flags_and_version & HEADER_VERSION_MASK != HEADER_VERSION {
            return Err(ConsoleBlasError::UnsupportedVersion {
                version: h.flags_and_version & HEADER_VERSION_MASK,
            });
        }
        if h.flags_and_version & HEADER_FLAG_COMPRESSED != 0 {
            return Err(ConsoleBlasError::Compressed {
                flags_and_version: h.flags_and_version,
            });
        }
        if h.quantization_word & QUANTIZATION_FLAGS != 0 {
            return Err(ConsoleBlasError::Quantized {
                quantization_word: h.quantization_word,
            });
        }
        Ok(h)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, ConsoleBlasError> {
        let h = Self::fields(bytes)?;
        if h.root_node_ptr != NODE_PTR_INVALID && !node_in_bounds(h.root_node_ptr, bytes.len()) {
            return Err(ConsoleBlasError::RootOutOfBounds {
                root_node_ptr: h.root_node_ptr,
                actual_bytes: bytes.len(),
            });
        }
        Ok(h)
    }

    pub const fn is_empty(&self) -> bool {
        self.root_node_ptr == NODE_PTR_INVALID
    }

    pub fn fits_extent(&self, extent: u64) -> bool {
        let root_in = self.root_node_ptr == NODE_PTR_INVALID
            || usize::try_from(extent).is_ok_and(|len| node_in_bounds(self.root_node_ptr, len));
        root_in
            && u64::from(self.first_node_offset) < extent
            && u64::from(self.parent_table_offset) < extent
            && self.num_leaves != 0
    }
}

fn node_in_bounds(ptr: u32, len: usize) -> bool {
    let at = node_offset(ptr);
    at >= HEADER_SIZE as u64
        && at
            .checked_add(NodeKind::of(ptr).bytes() as u64)
            .is_some_and(|end| end <= len as u64)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConsoleTriangleLeaf {
    pub verts: [[f32; 3]; 4],
    pub geometry_index_and_flags: u32,
    pub prim_id_0: u32,
    pub prim_id_1: u32,
    pub triangle_id: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SkipReason {
    InactiveLeaf,
    Dropped,
    NoSecondTriangle,
    NonFinite,
}

impl ConsoleTriangleLeaf {
    pub fn parse(bytes: &[u8]) -> Result<Self, ConsoleBlasError> {
        if bytes.len() < NODE_UNIT {
            return Err(ConsoleBlasError::TruncatedLeaf {
                actual_bytes: bytes.len(),
            });
        }
        let v = |k: usize| {
            [
                float(bytes, 12 * k),
                float(bytes, 12 * k + 4),
                float(bytes, 12 * k + 8),
            ]
        };
        Ok(Self {
            verts: [v(0), v(1), v(2), v(3)],
            geometry_index_and_flags: word(bytes, 0x30),
            prim_id_0: word(bytes, 0x34),
            prim_id_1: word(bytes, 0x38),
            triangle_id: word(bytes, 0x3c),
        })
    }

    pub const fn geometry_index(&self) -> u32 {
        self.geometry_index_and_flags >> 8
    }

    pub const fn geometry_flags(&self) -> u32 {
        self.geometry_index_and_flags & 0x7f
    }

    pub const fn has_second_triangle(&self) -> bool {
        self.geometry_index_and_flags & LEAF_HAS_SECOND_TRIANGLE != 0
    }

    pub fn triangle(&self, second: bool) -> Result<([[f32; 3]; 3], u32), SkipReason> {
        if self.triangle_id == 0 {
            return Err(SkipReason::InactiveLeaf);
        }
        if second && !self.has_second_triangle() {
            return Err(SkipReason::NoSecondTriangle);
        }
        let (corners, primitive) = if second {
            (
                [self.verts[1], self.verts[3], self.verts[2]],
                self.prim_id_1,
            )
        } else {
            (
                [self.verts[0], self.verts[1], self.verts[2]],
                self.prim_id_0,
            )
        };
        let verts = reported_order(corners, self.triangle_id >> (8 * u32::from(second)));
        if primitive == PRIMITIVE_DROPPED {
            return Err(SkipReason::Dropped);
        }
        if verts.iter().flatten().any(|c| !c.is_finite()) {
            return Err(SkipReason::NonFinite);
        }
        Ok((verts, primitive))
    }
}

/// A triangle's stored corners, turned so a host ray query's barycentrics (the weights of corners
/// 1 and 2) are the two the console reports. The leaf's `TRIANGLE_ID` selects them (bits 0-1 and 2-3, from `[u, v, w, u]`) as
/// `gfx10/exec/bvh.rs` reads it. Only a winding-preserving turn is applied; a repeated or reversing selector keeps the stored order.
fn reported_order(corners: [[f32; 3]; 3], selector: u32) -> [[f32; 3]; 3] {
    let corner = |bits: u32| match bits & 3 {
        3 => 0,
        k => k as usize,
    };
    match (corner(selector), corner(selector >> 2)) {
        (0, 1) => [corners[2], corners[0], corners[1]],
        (2, 0) => [corners[1], corners[2], corners[0]],
        _ => corners,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GeometryTriangles {
    pub flags: u32,
    pub flags_mismatched: usize,
    pub vertices: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    /// The title's `PrimitiveIndex` of each triangle, in build order: the card reports a hit's
    /// position here as its primitive index, and this gives back the title's.
    pub primitive_indices: Vec<u32>,
}

impl GeometryTriangles {
    pub fn triangle_count(&self) -> u32 {
        self.primitive_indices.len() as u32
    }

    pub fn max_vertex(&self) -> u32 {
        (self.vertices.len() as u32).saturating_sub(1)
    }

    pub fn opaque(&self) -> bool {
        self.flags & LEAF_FLAG_OPAQUE != 0
    }

    pub fn to_vk_triangles(
        &self,
        vertex_address: VkDeviceAddress,
        index_address: VkDeviceAddress,
    ) -> VkAccelerationStructureGeometryTrianglesDataKHR {
        VkAccelerationStructureGeometryTrianglesDataKHR {
            sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_TRIANGLES_DATA_KHR,
            pNext: std::ptr::null(),
            vertexFormat: VK_FORMAT_R32G32B32_SFLOAT,
            vertexData: VkDeviceOrHostAddressConstKHR {
                deviceAddress: vertex_address,
            },
            vertexStride: 12,
            maxVertex: self.max_vertex(),
            indexType: VK_INDEX_TYPE_UINT32,
            indexData: VkDeviceOrHostAddressConstKHR {
                deviceAddress: index_address,
            },
            transformData: VkDeviceOrHostAddressConstKHR { deviceAddress: 0 },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractStats {
    pub box16_nodes: usize,
    pub box32_nodes: usize,
    pub triangles: usize,
    pub inactive_leaf: usize,
    pub dropped: usize,
    pub no_second_triangle: usize,
    pub non_finite: usize,
    pub unreached_second_triangles: usize,
    pub procedural_leaves: usize,
    pub unexpected_kinds: usize,
    pub out_of_bounds: usize,
    pub repeated: usize,
}

pub const MOST_BYTES: u64 = 256 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    Unreadable {
        at: u64,
        bytes: u64,
    },
    TooLarge {
        bytes: u64,
    },
    Parse(ConsoleBlasError),
}

pub fn extract_triangles_at(
    bvh_va: u64,
    mut read: impl FnMut(u64, &mut [u8]) -> bool,
) -> Result<ExtractedConsoleBlas, ReadError> {
    let mut head = [0u8; HEADER_SIZE];
    if !read(bvh_va, &mut head) {
        return Err(ReadError::Unreadable {
            at: bvh_va,
            bytes: HEADER_SIZE as u64,
        });
    }
    ConsoleBlasHeader::fields(&head).map_err(ReadError::Parse)?;
    let bytes = (u64::from(word(&head, 0x04)) + 1) * NODE_UNIT as u64;
    if bytes > MOST_BYTES {
        return Err(ReadError::TooLarge { bytes });
    }
    let mut all = vec![0u8; bytes as usize];
    if !read(bvh_va, &mut all) {
        return Err(ReadError::Unreadable { at: bvh_va, bytes });
    }
    extract_triangles(&all).map_err(ReadError::Parse)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExtractedConsoleBlas {
    pub header: Option<ConsoleBlasHeader>,
    pub geometries: Vec<GeometryTriangles>,
    pub stats: ExtractStats,
}

pub fn extract_triangles(bytes: &[u8]) -> Result<ExtractedConsoleBlas, ConsoleBlasError> {
    let header = ConsoleBlasHeader::parse(bytes)?;
    let mut out = ExtractedConsoleBlas {
        header: Some(header),
        ..Default::default()
    };
    if header.is_empty() {
        return Ok(out);
    }
    let stats = &mut out.stats;
    let mut seen = HashSet::new();
    let mut pairs = HashSet::new();
    let mut seconds = HashSet::new();
    let mut stack = vec![header.root_node_ptr];
    while let Some(raw) = stack.pop() {
        if raw == NODE_PTR_INVALID {
            continue;
        }
        let ptr = raw & NODE_PTR_MASK;
        if !seen.insert(ptr) {
            stats.repeated += 1;
            continue;
        }
        if !node_in_bounds(ptr, bytes.len()) {
            stats.out_of_bounds += 1;
            continue;
        }
        let at = node_offset(ptr) as usize;
        let kind = NodeKind::of(ptr);
        match kind {
            NodeKind::Box16 | NodeKind::Box32 => {
                if kind == NodeKind::Box16 {
                    stats.box16_nodes += 1;
                } else {
                    stats.box32_nodes += 1;
                }
                // Pushed in reverse, so children come off the stack in slot order.
                stack.extend((0..4).rev().map(|k| word(bytes, at + 4 * k)));
            }
            NodeKind::Triangle0 | NodeKind::Triangle1 => {
                let leaf = ConsoleTriangleLeaf::parse(&bytes[at..at + NODE_UNIT])?;
                let second = kind == NodeKind::Triangle1;
                if second {
                    seconds.insert(at);
                } else if leaf.has_second_triangle() && leaf.triangle_id != 0 {
                    pairs.insert(at);
                }
                match leaf.triangle(second) {
                    Ok((verts, primitive)) => {
                        let g = leaf.geometry_index() as usize;
                        if out.geometries.len() <= g {
                            out.geometries
                                .resize_with(g + 1, GeometryTriangles::default);
                        }
                        let geometry = &mut out.geometries[g];
                        if geometry.primitive_indices.is_empty() {
                            geometry.flags = leaf.geometry_flags();
                        } else if geometry.flags != leaf.geometry_flags() {
                            geometry.flags_mismatched += 1;
                        }
                        let first = geometry.vertices.len() as u32;
                        geometry.vertices.extend_from_slice(&verts);
                        geometry
                            .indices
                            .extend_from_slice(&[first, first + 1, first + 2]);
                        geometry.primitive_indices.push(primitive);
                        stats.triangles += 1;
                    }
                    Err(SkipReason::InactiveLeaf) => stats.inactive_leaf += 1,
                    Err(SkipReason::Dropped) => stats.dropped += 1,
                    Err(SkipReason::NoSecondTriangle) => stats.no_second_triangle += 1,
                    Err(SkipReason::NonFinite) => stats.non_finite += 1,
                }
            }
            NodeKind::Procedural => stats.procedural_leaves += 1,
            NodeKind::Triangle2 | NodeKind::Triangle3 | NodeKind::Instance => {
                stats.unexpected_kinds += 1
            }
        }
    }
    stats.unreached_second_triangles = pairs.difference(&seconds).count();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Image(Vec<u8>);

    impl Image {
        fn new(units: usize, root: u32) -> Self {
            let mut b = vec![0u8; units * NODE_UNIT];
            b[0..4].copy_from_slice(&(HEADER_FLAG_IS_BLAS | HEADER_VERSION).to_le_bytes());
            b[4..8].copy_from_slice(&(units as u32 - 1).to_le_bytes());
            b[0x30..0x34].copy_from_slice(&root.to_le_bytes());
            b[0x34..0x38].copy_from_slice(&64u32.to_le_bytes());
            b[0x3c..0x40].copy_from_slice(&0x007f_7f7fu32.to_le_bytes());
            Self(b)
        }

        fn put(&mut self, at: usize, w: u32) {
            self.0[at..at + 4].copy_from_slice(&w.to_le_bytes());
        }

        fn children(&mut self, unit: usize, children: [u32; 4]) {
            for (k, c) in children.into_iter().enumerate() {
                self.put(unit * NODE_UNIT + 4 * k, c);
            }
        }

        fn leaf(
            &mut self,
            unit: usize,
            verts: [[f32; 3]; 4],
            geometry_word: u32,
            prims: [u32; 2],
            triangle_id: u32,
        ) {
            let at = unit * NODE_UNIT;
            for (k, v) in verts.iter().flatten().enumerate() {
                self.put(at + 4 * k, v.to_bits());
            }
            self.put(at + 0x30, geometry_word);
            self.put(at + 0x34, prims[0]);
            self.put(at + 0x38, prims[1]);
            self.put(at + 0x3c, triangle_id);
        }
    }

    const fn ptr(unit: u32, kind: u32) -> u32 {
        (unit << 3) | kind
    }

    const QUAD: [[f32; 3]; 4] = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [1.0, 1.0, 0.0],
    ];

    fn reported(weights: [f32; 3], selector: u32) -> (f32, f32) {
        let pick =
            |bits: u32| [weights[0], weights[1], weights[2], weights[0]][(bits & 3) as usize];
        (pick(selector), pick(selector >> 2))
    }

    #[test]
    fn a_turned_triangle_reports_the_consoles_barycentrics() {
        let corners = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let weights = [0.41857, 0.36211, 0.21932];
        let at = |c: [f32; 3]| corners.iter().position(|&s| s == c).unwrap();
        for selector in [0x09, 0x04, 0x02, 0x07] {
            let turned = reported_order(corners, selector);
            let host = (weights[at(turned[1])], weights[at(turned[2])]);
            assert_eq!(host, reported(weights, selector), "selector {selector:#x}");
            let winding = |t: [[f32; 3]; 3]| {
                (t[1][0] - t[0][0]) * (t[2][1] - t[0][1])
                    - (t[1][1] - t[0][1]) * (t[2][0] - t[0][0])
            };
            assert_eq!(
                winding(turned).signum(),
                winding(corners).signum(),
                "selector {selector:#x}"
            );
        }
        for selector in [0x06, 0x01, 0x05, 0x0f] {
            assert_eq!(
                reported_order(corners, selector),
                corners,
                "selector {selector:#x}"
            );
        }
    }

    #[test]
    fn each_triangle_of_a_leaf_is_turned_by_its_own_selector_byte() {
        let mut img = Image::new(2, ptr(1, 0));
        img.leaf(1, QUAD, LEAF_HAS_SECOND_TRIANGLE, [10, 11], 0x0204);
        let leaf = ConsoleTriangleLeaf::parse(&img.0[NODE_UNIT..2 * NODE_UNIT]).unwrap();
        let (first, _) = leaf.triangle(false).unwrap();
        assert_eq!(first, [QUAD[2], QUAD[0], QUAD[1]]);
        let (second, _) = leaf.triangle(true).unwrap();
        assert_eq!(second, [QUAD[3], QUAD[2], QUAD[1]]);
    }

    #[test]
    fn node_pointers_decode_as_the_walks_read_them() {
        for (ptr, kind, offset) in [
            (0x65, NodeKind::Box32, 0x300),
            (0x4000_000d, NodeKind::Box32, 64),
            (0x16, NodeKind::Instance, 0x80),
        ] {
            assert_eq!((NodeKind::of(ptr), node_offset(ptr)), (kind, offset), "{ptr:#x}");
        }
        assert_eq!(NodeKind::Box32.bytes(), 128);
        assert_eq!(NodeKind::Box16.bytes(), 64);
    }

    #[test]
    fn a_leaf_root_gives_one_triangle_with_its_primitive_index() {
        let mut img = Image::new(2, ptr(1, 0));
        img.leaf(
            1,
            QUAD,
            (3 << 8) | LEAF_FLAG_OPAQUE,
            [77, PRIMITIVE_DROPPED],
            0x09,
        );
        let out = extract_triangles(&img.0).unwrap();
        assert_eq!(out.geometries.len(), 4);
        assert!(out.geometries[..3].iter().all(|g| g.triangle_count() == 0));
        let g = &out.geometries[3];
        assert_eq!(g.vertices, [QUAD[0], QUAD[1], QUAD[2]]);
        assert_eq!(g.indices, [0, 1, 2]);
        assert_eq!(g.primitive_indices, [77]);
        assert!(g.opaque());
        assert_eq!(g.max_vertex(), 2);
        assert_eq!(out.stats.triangles, 1);
    }

    #[test]
    fn a_pair_gives_both_triangles_through_kinds_0_and_1() {
        let mut img = Image::new(4, ptr(1, 5));
        img.children(
            1,
            [ptr(3, 0), ptr(3, 1), NODE_PTR_INVALID, NODE_PTR_INVALID],
        );
        img.leaf(
            3,
            QUAD,
            LEAF_HAS_SECOND_TRIANGLE,
            [10, 11],
            0x0909,
        );
        let out = extract_triangles(&img.0).unwrap();
        let g = &out.geometries[0];
        assert_eq!(
            g.vertices,
            [QUAD[0], QUAD[1], QUAD[2], QUAD[1], QUAD[3], QUAD[2]]
        );
        assert_eq!(g.indices, [0, 1, 2, 3, 4, 5]);
        assert_eq!(g.primitive_indices, [10, 11]);
        assert!(!g.opaque());
        assert_eq!(out.stats.box32_nodes, 1);
        assert_eq!(out.stats.unreached_second_triangles, 0);
    }

    #[test]
    fn the_vulkan_description_has_the_formats_and_max_vertex() {
        let mut img = Image::new(2, ptr(1, 0));
        img.leaf(1, QUAD, 0, [5, PRIMITIVE_DROPPED], 0x09);
        let out = extract_triangles(&img.0).unwrap();
        let vk = out.geometries[0].to_vk_triangles(0x1000, 0x2000);
        assert_eq!(
            vk.sType,
            VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_TRIANGLES_DATA_KHR
        );
        assert_eq!(vk.vertexFormat, VK_FORMAT_R32G32B32_SFLOAT);
        assert_eq!(vk.vertexStride, 12);
        assert_eq!(vk.maxVertex, 2);
        assert_eq!(vk.indexType, VK_INDEX_TYPE_UINT32);
        assert!(vk.pNext.is_null());
    }

    #[rustfmt::skip]
    const FIXTURE: [u8; 256] = {
        let mut b = [0u8; 256];
        let words: [(usize, u32); 26] = [
            (0x00, 0x8000_0006), (0x04, 3), (0x0c, 1), (0x30, 0x0000_000d), (0x34, 0xc0), (0x3c, 0x007f_7f7f),
            (0x40, 0x18), (0x44, 0x19), (0x48, 0xffff_ffff), (0x4c, 0xffff_ffff),
            (0xc0, 0), (0xc4, 0), (0xc8, 0x4000_0000),
            (0xcc, 0x4080_0000), (0xd0, 0), (0xd4, 0x4000_0000),
            (0xd8, 0), (0xdc, 0x4080_0000), (0xe0, 0x4000_0000),
            (0xe4, 0x4080_0000), (0xe8, 0x4080_0000), (0xec, 0x4000_0000),
            (0xf0, (2 << 8) | 0x80 | 0x01), (0xf4, 40), (0xf8, 41), (0xfc, 0x0909),
        ];
        let mut k = 0;
        while k < words.len() {
            let (at, w) = words[k];
            let le = w.to_le_bytes();
            b[at] = le[0];
            b[at + 1] = le[1];
            b[at + 2] = le[2];
            b[at + 3] = le[3];
            k += 1;
        }
        b
    };

    #[test]
    fn fixture_bytes_decode_to_a_two_triangle_geometry() {
        let leaf = ConsoleTriangleLeaf::parse(&FIXTURE[0xc0..]).unwrap();
        assert_eq!((leaf.geometry_index(), leaf.geometry_flags()), (2, 1));
        assert!(leaf.has_second_triangle());
        assert_eq!((leaf.prim_id_0, leaf.prim_id_1, leaf.triangle_id), (40, 41, 0x0909));
        let out = extract_triangles(&FIXTURE).unwrap();
        let h = out.header.unwrap();
        assert_eq!(
            (h.root_node_ptr, h.first_node_offset, h.num_leaves),
            (0x0d, 0xc0, 1)
        );
        assert_eq!(out.geometries.len(), 3);
        let g = &out.geometries[2];
        let (v0, v1, v2, v3) = (
            [0.0, 0.0, 2.0],
            [4.0, 0.0, 2.0],
            [0.0, 4.0, 2.0],
            [4.0, 4.0, 2.0],
        );
        assert_eq!(g.vertices, [v0, v1, v2, v1, v3, v2]);
        assert_eq!(g.indices, [0, 1, 2, 3, 4, 5]);
        assert_eq!(g.primitive_indices, [40, 41]);
        assert!(g.opaque());
        assert_eq!(
            out.stats,
            ExtractStats {
                box32_nodes: 1,
                triangles: 2,
                ..Default::default()
            }
        );
    }

    #[test]
    fn reading_by_address_takes_the_size_from_the_header() {
        const BASE: u64 = 0x1_5ecf_e300;
        let read = |at: u64, out: &mut [u8]| {
            let off = at.checked_sub(BASE).map(|o| o as usize);
            match off {
                Some(o) if o + out.len() <= FIXTURE.len() => {
                    out.copy_from_slice(&FIXTURE[o..o + out.len()]);
                    true
                }
                _ => false,
            }
        };
        let out = extract_triangles_at(BASE, read).unwrap();
        assert_eq!(out.geometries[2].primitive_indices, [40, 41]);
        assert_eq!(
            extract_triangles_at(BASE - 64, read),
            Err(ReadError::Unreadable {
                at: BASE - 64,
                bytes: 64
            })
        );

        let short = |image: [u8; 256]| {
            move |at: u64, out: &mut [u8]| {
                at == BASE && out.len() <= image.len() && {
                    out.copy_from_slice(&image[..out.len()]);
                    true
                }
            }
        };
        let mut grown = FIXTURE;
        grown[4] = 4;
        assert_eq!(
            extract_triangles_at(BASE, short(grown)),
            Err(ReadError::Unreadable {
                at: BASE,
                bytes: 320
            })
        );
        grown[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            extract_triangles_at(BASE, short(grown)),
            Err(ReadError::TooLarge { .. })
        ));
    }
}
