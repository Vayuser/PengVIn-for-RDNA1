use std::ops::Range;

use crate::vk::ffi::{VkAccelerationStructureInstanceKHR, VkTransformMatrixKHR};

pub const CONSOLE_BVH_HEADER_SIZE: usize = 64;

pub const CONSOLE_INSTANCE_LEAF_SIZE: usize = 128;

/// Alignment of `first_node_offset` for console TLAS buffers (`0x18000cc00`).
pub const CONSOLE_TLAS_NODE_ALIGNMENT: usize = 128;

pub const BVH_HEADER_VERSION: u32 = 6;

pub const BVH_HEADER_VERSION_MASK: u32 = 0x0000_00ff;

pub const BVH_HEADER_FLAG_IS_BLAS: u32 = 0x8000_0000;

pub const BVH_HEADER_FLAG_COMPRESSED: u32 = 0x0100_0000;

pub const BVH_HEADER_FLAG_ALLOW_UPDATE: u32 = 0x0004_0000;

pub const BVH_NODE_PTR_INVALID: u32 = u32::MAX;

pub const INSTANCE_EMPTY_BLAS_ROOT: u32 = 0x3fff_ffff;

pub const INSTANCE_FLAG_TRANSLATION_ONLY: u32 = 0x8000_0000;

pub const BVH_DEFAULT_QUANTIZATION_WORD: u32 = 0x007f_7f7f;

pub const IDENTITY_TRANSFORM_3X4: [[f32; 4]; 3] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

/// Mask retaining the 24-bit `instanceCustomIndex` while clearing the 8-bit `mask` (bits `[31:24]`).
pub const INSTANCE_CUSTOM_INDEX_MASK: u32 = 0x00ff_ffff;

/// Mask retaining the 24-bit SBT record offset while clearing the 8-bit flags (bits `[31:24]`).
pub const INSTANCE_SBT_OFFSET_MASK: u32 = 0x00ff_ffff;

pub const VK_GEOMETRY_INSTANCE_TRIANGLE_FACING_CULL_DISABLE_BIT_KHR: u8 = 0x01;
pub const VK_GEOMETRY_INSTANCE_TRIANGLE_FLIP_FACING_BIT_KHR: u8 = 0x02;
pub const VK_GEOMETRY_INSTANCE_FORCE_OPAQUE_BIT_KHR: u8 = 0x04;
pub const VK_GEOMETRY_INSTANCE_FORCE_NO_OPAQUE_BIT_KHR: u8 = 0x08;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleTlasError {
    TruncatedHeader { actual_bytes: usize },
    NotATlas { flags_and_version: u32 },
    UnsupportedVersion { version: u32 },
    MisalignedFirstNodeOffset { first_node_offset: u32 },
    FirstNodeOverlapsHeader { first_node_offset: u32 },
    LeafTableOverflow {
        first_node_offset: u32,
        num_leaves: u32,
    },
    TruncatedLeafTable {
        required_bytes: usize,
        actual_bytes: usize,
    },
    TruncatedInstanceLeaf { actual_bytes: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransformError {
    NonFinite,
    Singular,
    Overflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NeutralizeReason {
    InactiveMask,
    EmptyBlas,
    UnmappedBlas,
    NonFiniteTransform,
    SingularTransform,
    OverflowingTransform,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractStats {
    pub total: usize,
    pub valid: usize,
    pub inactive_mask: usize,
    pub empty_blas: usize,
    pub unmapped_blas: usize,
    pub non_finite_transform: usize,
    pub singular_transform: usize,
    pub overflowing_transform: usize,
}

impl ExtractStats {
    #[inline]
    pub const fn neutralized(self) -> usize {
        self.inactive_mask
            + self.empty_blas
            + self.unmapped_blas
            + self.non_finite_transform
            + self.singular_transform
            + self.overflowing_transform
    }

    fn record_neutralized(&mut self, reason: NeutralizeReason) {
        match reason {
            NeutralizeReason::InactiveMask => self.inactive_mask += 1,
            NeutralizeReason::EmptyBlas => self.empty_blas += 1,
            NeutralizeReason::UnmappedBlas => self.unmapped_blas += 1,
            NeutralizeReason::NonFiniteTransform => self.non_finite_transform += 1,
            NeutralizeReason::SingularTransform => self.singular_transform += 1,
            NeutralizeReason::OverflowingTransform => self.overflowing_transform += 1,
        }
    }
}

#[inline]
fn read_le_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

#[inline]
fn read_le_f32(bytes: &[u8], offset: usize) -> f32 {
    f32::from_bits(read_le_u32(bytes, offset))
}

#[inline]
fn determinant_3x3_f64_from_f32(m: &[[f32; 4]; 3]) -> f64 {
    let a = f64::from(m[0][0]);
    let b = f64::from(m[0][1]);
    let c = f64::from(m[0][2]);
    let d = f64::from(m[1][0]);
    let e = f64::from(m[1][1]);
    let f = f64::from(m[1][2]);
    let g = f64::from(m[2][0]);
    let h = f64::from(m[2][1]);
    let i = f64::from(m[2][2]);

    a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
}

#[inline]
fn validate_output_transform_3x4(matrix: &[[f32; 4]; 3]) -> Result<(), TransformError> {
    for row in matrix {
        for &v in row {
            if !v.is_finite() {
                return Err(TransformError::Overflow);
            }
        }
    }
    let det = determinant_3x3_f64_from_f32(matrix);
    if !det.is_finite() || !(det as f32).is_finite() {
        return Err(TransformError::Overflow);
    }
    if det == 0.0 {
        return Err(TransformError::Singular);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConsoleTlasHeader {
    pub flags_and_version: u32,
    pub last_unit_64b: u32,
    pub reserved_08: u32,
    pub num_leaves: u32,
    pub aabb_min: [f32; 3],
    pub aabb_max: [f32; 3],
    pub internal_meta: u32,
    pub update_table_offset: u32,
    pub root_node_ptr: u32,
    pub first_node_offset: u32,
    pub parent_table_offset: u32,
    pub quantization_word: u32,
}

impl ConsoleTlasHeader {
    pub fn parse(bytes: &[u8]) -> Result<Self, ConsoleTlasError> {
        if bytes.len() < CONSOLE_BVH_HEADER_SIZE {
            return Err(ConsoleTlasError::TruncatedHeader {
                actual_bytes: bytes.len(),
            });
        }
        let flags_and_version = read_le_u32(bytes, 0x00);
        if (flags_and_version & BVH_HEADER_FLAG_IS_BLAS) != 0 {
            return Err(ConsoleTlasError::NotATlas { flags_and_version });
        }
        let version = flags_and_version & BVH_HEADER_VERSION_MASK;
        if version != BVH_HEADER_VERSION {
            return Err(ConsoleTlasError::UnsupportedVersion { version });
        }

        Ok(Self {
            flags_and_version,
            last_unit_64b: read_le_u32(bytes, 0x04),
            reserved_08: read_le_u32(bytes, 0x08),
            num_leaves: read_le_u32(bytes, 0x0c),
            aabb_min: [
                read_le_f32(bytes, 0x10),
                read_le_f32(bytes, 0x14),
                read_le_f32(bytes, 0x18),
            ],
            aabb_max: [
                read_le_f32(bytes, 0x1c),
                read_le_f32(bytes, 0x20),
                read_le_f32(bytes, 0x24),
            ],
            internal_meta: read_le_u32(bytes, 0x28),
            update_table_offset: read_le_u32(bytes, 0x2c),
            root_node_ptr: read_le_u32(bytes, 0x30),
            first_node_offset: read_le_u32(bytes, 0x34),
            parent_table_offset: read_le_u32(bytes, 0x38),
            quantization_word: read_le_u32(bytes, 0x3c),
        })
    }

    #[inline]
    pub const fn version(&self) -> u32 {
        self.flags_and_version & BVH_HEADER_VERSION_MASK
    }

    #[inline]
    pub const fn is_blas(&self) -> bool {
        (self.flags_and_version & BVH_HEADER_FLAG_IS_BLAS) != 0
    }

    #[inline]
    pub const fn total_bytes(&self) -> u64 {
        (self.last_unit_64b as u64 + 1) * 64
    }

    pub fn leaf_table_range(&self) -> Result<Range<usize>, ConsoleTlasError> {
        if self.num_leaves == 0 {
            return Ok(0..0);
        }
        let start = self.first_node_offset as usize;
        if start < CONSOLE_BVH_HEADER_SIZE {
            return Err(ConsoleTlasError::FirstNodeOverlapsHeader {
                first_node_offset: self.first_node_offset,
            });
        }
        if !start.is_multiple_of(CONSOLE_TLAS_NODE_ALIGNMENT) {
            return Err(ConsoleTlasError::MisalignedFirstNodeOffset {
                first_node_offset: self.first_node_offset,
            });
        }
        let byte_len = (self.num_leaves as usize)
            .checked_mul(CONSOLE_INSTANCE_LEAF_SIZE)
            .ok_or(ConsoleTlasError::LeafTableOverflow {
                first_node_offset: self.first_node_offset,
                num_leaves: self.num_leaves,
            })?;
        let end = start
            .checked_add(byte_len)
            .ok_or(ConsoleTlasError::LeafTableOverflow {
                first_node_offset: self.first_node_offset,
                num_leaves: self.num_leaves,
            })?;
        Ok(start..end)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConsoleInstanceLeaf {
    /// `+0x00..+0x2f`: Object-to-world 3×4 row-major transform copied by `LoadInstances`.
    pub object_to_world: [[f32; 4]; 3],
    /// `+0x30`: `InstanceID[23:0] | InstanceMask[31:24]`.
    pub instance_id_and_mask: u32,
    /// `+0x34`: `SbtOffset[23:0] | InstanceFlags[31:24]`.
    pub contribution_and_flags: u32,
    /// `+0x38`: `child_blas_root_ptr[29:0] | bit31(is_translation_only)`.
    pub child_root_and_flags: u32,
    /// `+0x3c`: `low32(effective_child_blas_va >> 8)`.
    pub child_blas_va_shr8: u32,
    /// `+0x40..+0x4b`: World-to-object translation `-M_w2o * t_o2w`.
    pub inv_translation: [f32; 3],
    /// `+0x4c..+0x6f`: World-to-object 3×3 row-major linear matrix `M_w2o`.
    pub inv_linear_3x3: [[f32; 3]; 3],
    /// `+0x70`: `InstanceIndex`.
    pub instance_index: u32,
    /// `+0x74`: `parent_node_ptr`.
    pub parent_node_ptr: u32,
    /// `+0x78`: child BLAS `header[15]` quantization word.
    pub child_quantization_word: u32,
    /// `+0x7c`: reserved.
    pub reserved_7c: u32,
}

impl ConsoleInstanceLeaf {
    pub fn parse(bytes: &[u8]) -> Result<Self, ConsoleTlasError> {
        if bytes.len() < CONSOLE_INSTANCE_LEAF_SIZE {
            return Err(ConsoleTlasError::TruncatedInstanceLeaf {
                actual_bytes: bytes.len(),
            });
        }
        let object_to_world = [
            [
                read_le_f32(bytes, 0x00),
                read_le_f32(bytes, 0x04),
                read_le_f32(bytes, 0x08),
                read_le_f32(bytes, 0x0c),
            ],
            [
                read_le_f32(bytes, 0x10),
                read_le_f32(bytes, 0x14),
                read_le_f32(bytes, 0x18),
                read_le_f32(bytes, 0x1c),
            ],
            [
                read_le_f32(bytes, 0x20),
                read_le_f32(bytes, 0x24),
                read_le_f32(bytes, 0x28),
                read_le_f32(bytes, 0x2c),
            ],
        ];
        let inv_translation = [
            read_le_f32(bytes, 0x40),
            read_le_f32(bytes, 0x44),
            read_le_f32(bytes, 0x48),
        ];
        let inv_linear_3x3 = [
            [
                read_le_f32(bytes, 0x4c),
                read_le_f32(bytes, 0x50),
                read_le_f32(bytes, 0x54),
            ],
            [
                read_le_f32(bytes, 0x58),
                read_le_f32(bytes, 0x5c),
                read_le_f32(bytes, 0x60),
            ],
            [
                read_le_f32(bytes, 0x64),
                read_le_f32(bytes, 0x68),
                read_le_f32(bytes, 0x6c),
            ],
        ];
        Ok(Self {
            object_to_world,
            instance_id_and_mask: read_le_u32(bytes, 0x30),
            contribution_and_flags: read_le_u32(bytes, 0x34),
            child_root_and_flags: read_le_u32(bytes, 0x38),
            child_blas_va_shr8: read_le_u32(bytes, 0x3c),
            inv_translation,
            inv_linear_3x3,
            instance_index: read_le_u32(bytes, 0x70),
            parent_node_ptr: read_le_u32(bytes, 0x74),
            child_quantization_word: read_le_u32(bytes, 0x78),
            reserved_7c: read_le_u32(bytes, 0x7c),
        })
    }

    #[inline]
    pub const fn instance_custom_index(&self) -> u32 {
        self.instance_id_and_mask & INSTANCE_CUSTOM_INDEX_MASK
    }

    #[inline]
    pub const fn instance_mask(&self) -> u8 {
        (self.instance_id_and_mask >> 24) as u8
    }

    #[inline]
    pub const fn sbt_record_offset(&self) -> u32 {
        self.contribution_and_flags & INSTANCE_SBT_OFFSET_MASK
    }

    #[inline]
    pub const fn instance_flags(&self) -> u8 {
        (self.contribution_and_flags >> 24) as u8
    }

    #[inline]
    pub const fn is_translation_only(&self) -> bool {
        (self.child_root_and_flags & INSTANCE_FLAG_TRANSLATION_ONLY) != 0
    }

    #[inline]
    pub const fn blas_base_va(&self) -> u64 {
        (self.child_blas_va_shr8 as u64) << 8
    }

    #[inline]
    pub const fn child_blas_root_ptr(&self) -> Option<u32> {
        let raw = self.child_root_and_flags & 0x3fff_ffff;
        if raw == INSTANCE_EMPTY_BLAS_ROOT || self.child_blas_va_shr8 == 0 {
            None
        } else {
            Some(raw)
        }
    }

    #[inline]
    pub const fn object_to_world_translation(&self) -> [f32; 3] {
        [
            self.object_to_world[0][3],
            self.object_to_world[1][3],
            self.object_to_world[2][3],
        ]
    }

    #[inline]
    fn neutralized_vk_instance(&self) -> VkAccelerationStructureInstanceKHR {
        VkAccelerationStructureInstanceKHR {
            transform: VkTransformMatrixKHR {
                matrix: IDENTITY_TRANSFORM_3X4,
            },
            instanceCustomIndexAndMask: self.instance_id_and_mask & INSTANCE_CUSTOM_INDEX_MASK,
            instanceShaderBindingTableRecordOffsetAndFlags: self.contribution_and_flags,
            accelerationStructureReference: 0,
        }
    }

    pub fn reconstruct_object_to_world(&self) -> Result<[[f32; 4]; 3], TransformError> {
        for &t in &self.inv_translation {
            if !t.is_finite() {
                return Err(TransformError::NonFinite);
            }
        }
        if self.is_translation_only() {
            return Ok([
                [1.0, 0.0, 0.0, -self.inv_translation[0]],
                [0.0, 1.0, 0.0, -self.inv_translation[1]],
                [0.0, 0.0, 1.0, -self.inv_translation[2]],
            ]);
        }

        let m_o2w = invert_world_to_object_3x3_f64(&self.inv_linear_3x3)?;
        let tx = f64::from(self.inv_translation[0]);
        let ty = f64::from(self.inv_translation[1]);
        let tz = f64::from(self.inv_translation[2]);

        let matrix = [
            [
                m_o2w[0][0] as f32,
                m_o2w[0][1] as f32,
                m_o2w[0][2] as f32,
                -(m_o2w[0][0] * tx + m_o2w[0][1] * ty + m_o2w[0][2] * tz) as f32,
            ],
            [
                m_o2w[1][0] as f32,
                m_o2w[1][1] as f32,
                m_o2w[1][2] as f32,
                -(m_o2w[1][0] * tx + m_o2w[1][1] * ty + m_o2w[1][2] * tz) as f32,
            ],
            [
                m_o2w[2][0] as f32,
                m_o2w[2][1] as f32,
                m_o2w[2][2] as f32,
                -(m_o2w[2][0] * tx + m_o2w[2][1] * ty + m_o2w[2][2] * tz) as f32,
            ],
        ];
        validate_output_transform_3x4(&matrix)?;
        Ok(matrix)
    }

    pub fn to_vk_instance(
        &self,
        mut map_blas: impl FnMut(u64) -> Option<u64>,
    ) -> (VkAccelerationStructureInstanceKHR, Option<NeutralizeReason>) {
        if self.instance_mask() == 0 {
            return (
                self.neutralized_vk_instance(),
                Some(NeutralizeReason::InactiveMask),
            );
        }
        if self.child_blas_root_ptr().is_none() {
            return (
                self.neutralized_vk_instance(),
                Some(NeutralizeReason::EmptyBlas),
            );
        }
        let matrix = match self.reconstruct_object_to_world() {
            Ok(m) => m,
            Err(TransformError::NonFinite) => {
                return (
                    self.neutralized_vk_instance(),
                    Some(NeutralizeReason::NonFiniteTransform),
                );
            }
            Err(TransformError::Singular) => {
                return (
                    self.neutralized_vk_instance(),
                    Some(NeutralizeReason::SingularTransform),
                );
            }
            Err(TransformError::Overflow) => {
                return (
                    self.neutralized_vk_instance(),
                    Some(NeutralizeReason::OverflowingTransform),
                );
            }
        };
        let Some(host_blas_bda) = map_blas(self.blas_base_va()).filter(|&addr| addr != 0) else {
            return (
                self.neutralized_vk_instance(),
                Some(NeutralizeReason::UnmappedBlas),
            );
        };

        (
            VkAccelerationStructureInstanceKHR {
                transform: VkTransformMatrixKHR { matrix },
                instanceCustomIndexAndMask: self.instance_id_and_mask,
                instanceShaderBindingTableRecordOffsetAndFlags: self.contribution_and_flags,
                accelerationStructureReference: host_blas_bda,
            },
            None,
        )
    }
}

pub struct ExtractedConsoleTlas {
    pub header: ConsoleTlasHeader,
    pub instances: Vec<VkAccelerationStructureInstanceKHR>,
    pub stats: ExtractStats,
}

pub fn invert_world_to_object_3x3_f64(
    w2o: &[[f32; 3]; 3],
) -> Result<[[f64; 3]; 3], TransformError> {
    for row in w2o {
        for &v in row {
            if !v.is_finite() {
                return Err(TransformError::NonFinite);
            }
        }
    }

    let a = f64::from(w2o[0][0]);
    let b = f64::from(w2o[0][1]);
    let c = f64::from(w2o[0][2]);
    let d = f64::from(w2o[1][0]);
    let e = f64::from(w2o[1][1]);
    let f = f64::from(w2o[1][2]);
    let g = f64::from(w2o[2][0]);
    let h = f64::from(w2o[2][1]);
    let i = f64::from(w2o[2][2]);

    let c00 = e * i - f * h;
    let c01 = h * c - b * i;
    let c02 = b * f - e * c;
    let c10 = g * f - d * i;
    let c11 = a * i - g * c;
    let c12 = d * c - a * f;
    let c20 = d * h - g * e;
    let c21 = g * b - a * h;
    let c22 = a * e - d * b;

    let det = a * c00 + d * c01 + g * c02;
    if !det.is_finite() {
        return Err(TransformError::Overflow);
    }
    if det == 0.0 {
        return Err(TransformError::Singular);
    }

    let inv = [
        [c00 / det, c01 / det, c02 / det],
        [c10 / det, c11 / det, c12 / det],
        [c20 / det, c21 / det, c22 / det],
    ];
    for row in &inv {
        for &v in row {
            if !v.is_finite() {
                return Err(TransformError::Overflow);
            }
        }
    }
    Ok(inv)
}

pub fn invert_and_compose_transform_3x4(
    w2o_3x3: &[[f32; 3]; 3],
    translation_o2w: [f32; 3],
) -> Result<[[f32; 4]; 3], TransformError> {
    for &t in &translation_o2w {
        if !t.is_finite() {
            return Err(TransformError::NonFinite);
        }
    }
    let m_o2w = invert_world_to_object_3x3_f64(w2o_3x3)?;
    let matrix = [
        [
            m_o2w[0][0] as f32,
            m_o2w[0][1] as f32,
            m_o2w[0][2] as f32,
            translation_o2w[0],
        ],
        [
            m_o2w[1][0] as f32,
            m_o2w[1][1] as f32,
            m_o2w[1][2] as f32,
            translation_o2w[1],
        ],
        [
            m_o2w[2][0] as f32,
            m_o2w[2][1] as f32,
            m_o2w[2][2] as f32,
            translation_o2w[2],
        ],
    ];
    validate_output_transform_3x4(&matrix)?;
    Ok(matrix)
}

pub fn extract_instances_into(
    bytes: &[u8],
    out: &mut Vec<VkAccelerationStructureInstanceKHR>,
    mut map_blas: impl FnMut(u64) -> Option<u64>,
) -> Result<(ConsoleTlasHeader, ExtractStats), ConsoleTlasError> {
    let header = ConsoleTlasHeader::parse(bytes)?;
    let range = header.leaf_table_range()?;
    if range.end > bytes.len() {
        return Err(ConsoleTlasError::TruncatedLeafTable {
            required_bytes: range.end,
            actual_bytes: bytes.len(),
        });
    }

    let count = header.num_leaves as usize;
    out.reserve(count);

    let mut stats = ExtractStats {
        total: count,
        ..ExtractStats::default()
    };

    for leaf_bytes in bytes[range].as_chunks::<CONSOLE_INSTANCE_LEAF_SIZE>().0 {
        let leaf = ConsoleInstanceLeaf::parse(leaf_bytes)?;
        let (vk_inst, reason) = leaf.to_vk_instance(&mut map_blas);
        match reason {
            None => stats.valid += 1,
            Some(r) => stats.record_neutralized(r),
        }
        out.push(vk_inst);
    }

    Ok((header, stats))
}

pub fn extract_instances(
    bytes: &[u8],
    map_blas: impl FnMut(u64) -> Option<u64>,
) -> Result<ExtractedConsoleTlas, ConsoleTlasError> {
    let mut instances = Vec::new();
    let (header, stats) = extract_instances_into(bytes, &mut instances, map_blas)?;
    Ok(ExtractedConsoleTlas {
        header,
        instances,
        stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn write_f32(buf: &mut [u8], off: usize, v: f32) {
        write_u32(buf, off, v.to_bits());
    }

    #[test]
    fn leaf_table_ends_at_the_first_internal_node() {
        for (count, first, last_unit, end, total) in [
            (1, 0x80, 5, 0x100, 0x180),
            (3, 0x80, 9, 0x200, 0x280),
            (7, 0x100, 19, 0x480, 0x500),
        ] {
            let mut bytes = [0; 64];
            write_u32(&mut bytes, 0x00, 6);
            write_u32(&mut bytes, 0x04, last_unit);
            write_u32(&mut bytes, 0x0c, count);
            write_u32(&mut bytes, 0x34, first);
            let header = ConsoleTlasHeader::parse(&bytes).unwrap();
            assert_eq!(header.total_bytes(), total);
            assert_eq!(header.leaf_table_range(), Ok(first as usize..end));
        }
        let mut blas = [0; 64];
        write_u32(&mut blas, 0, 0x8004_0006);
        assert!(matches!(
            ConsoleTlasHeader::parse(&blas),
            Err(ConsoleTlasError::NotATlas { .. })
        ));
    }

    fn encode_header(hdr: &ConsoleTlasHeader) -> [u8; CONSOLE_BVH_HEADER_SIZE] {
        let mut buf = [0u8; CONSOLE_BVH_HEADER_SIZE];
        write_u32(&mut buf, 0x00, hdr.flags_and_version);
        write_u32(&mut buf, 0x04, hdr.last_unit_64b);
        write_u32(&mut buf, 0x08, hdr.reserved_08);
        write_u32(&mut buf, 0x0c, hdr.num_leaves);
        for (i, &v) in hdr.aabb_min.iter().enumerate() {
            write_f32(&mut buf, 0x10 + i * 4, v);
        }
        for (i, &v) in hdr.aabb_max.iter().enumerate() {
            write_f32(&mut buf, 0x1c + i * 4, v);
        }
        write_u32(&mut buf, 0x28, hdr.internal_meta);
        write_u32(&mut buf, 0x2c, hdr.update_table_offset);
        write_u32(&mut buf, 0x30, hdr.root_node_ptr);
        write_u32(&mut buf, 0x34, hdr.first_node_offset);
        write_u32(&mut buf, 0x38, hdr.parent_table_offset);
        write_u32(&mut buf, 0x3c, hdr.quantization_word);
        buf
    }

    fn encode_leaf(leaf: &ConsoleInstanceLeaf) -> [u8; CONSOLE_INSTANCE_LEAF_SIZE] {
        let mut buf = [0u8; CONSOLE_INSTANCE_LEAF_SIZE];
        for (r, row) in leaf.object_to_world.iter().enumerate() {
            for (c, &value) in row.iter().enumerate() {
                write_f32(&mut buf, (r * 4 + c) * 4, value);
            }
        }
        write_u32(&mut buf, 0x30, leaf.instance_id_and_mask);
        write_u32(&mut buf, 0x34, leaf.contribution_and_flags);
        write_u32(&mut buf, 0x38, leaf.child_root_and_flags);
        write_u32(&mut buf, 0x3c, leaf.child_blas_va_shr8);
        for (i, &value) in leaf.inv_translation.iter().enumerate() {
            write_f32(&mut buf, 0x40 + i * 4, value);
        }
        for (r, row) in leaf.inv_linear_3x3.iter().enumerate() {
            for (c, &value) in row.iter().enumerate() {
                write_f32(&mut buf, 0x4c + (r * 3 + c) * 4, value);
            }
        }
        write_u32(&mut buf, 0x70, leaf.instance_index);
        write_u32(&mut buf, 0x74, leaf.parent_node_ptr);
        write_u32(&mut buf, 0x78, leaf.child_quantization_word);
        write_u32(&mut buf, 0x7c, leaf.reserved_7c);
        buf
    }

    fn make_tlas_header(num_leaves: u32, first_node_offset: u32) -> ConsoleTlasHeader {
        ConsoleTlasHeader {
            flags_and_version: BVH_HEADER_VERSION,
            last_unit_64b: (first_node_offset >> 6) + num_leaves * 2,
            reserved_08: 0,
            num_leaves,
            aabb_min: [-100.0, -200.0, -300.0],
            aabb_max: [100.0, 200.0, 300.0],
            internal_meta: 1,
            update_table_offset: 0,
            root_node_ptr: 0x45,
            first_node_offset,
            parent_table_offset: 0x40,
            quantization_word: BVH_DEFAULT_QUANTIZATION_WORD,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_leaf_from_o2w(
        o2w: [[f32; 4]; 3],
        custom_index: u32,
        mask: u8,
        sbt_offset: u32,
        flags: u8,
        blas_va: u64,
        instance_index: u32,
        translation_only: bool,
    ) -> ConsoleInstanceLeaf {
        let a = f64::from(o2w[0][0]);
        let b = f64::from(o2w[0][1]);
        let c = f64::from(o2w[0][2]);
        let d = f64::from(o2w[1][0]);
        let e = f64::from(o2w[1][1]);
        let f = f64::from(o2w[1][2]);
        let g = f64::from(o2w[2][0]);
        let h = f64::from(o2w[2][1]);
        let i = f64::from(o2w[2][2]);

        let c00 = e * i - f * h;
        let c01 = h * c - b * i;
        let c02 = b * f - e * c;
        let c10 = g * f - d * i;
        let c11 = a * i - g * c;
        let c12 = d * c - a * f;
        let c20 = d * h - g * e;
        let c21 = g * b - a * h;
        let c22 = a * e - d * b;

        let det = a * c00 + d * c01 + g * c02;
        let inv_det = if det != 0.0 { 1.0 / det } else { 0.0 };
        let inv = [
            [
                (c00 * inv_det) as f32,
                (c01 * inv_det) as f32,
                (c02 * inv_det) as f32,
            ],
            [
                (c10 * inv_det) as f32,
                (c11 * inv_det) as f32,
                (c12 * inv_det) as f32,
            ],
            [
                (c20 * inv_det) as f32,
                (c21 * inv_det) as f32,
                (c22 * inv_det) as f32,
            ],
        ];
        let tx = f64::from(o2w[0][3]);
        let ty = f64::from(o2w[1][3]);
        let tz = f64::from(o2w[2][3]);
        let inv_t = [
            -(f64::from(inv[0][0]) * tx + f64::from(inv[0][1]) * ty + f64::from(inv[0][2]) * tz)
                as f32,
            -(f64::from(inv[1][0]) * tx + f64::from(inv[1][1]) * ty + f64::from(inv[1][2]) * tz)
                as f32,
            -(f64::from(inv[2][0]) * tx + f64::from(inv[2][1]) * ty + f64::from(inv[2][2]) * tz)
                as f32,
        ];
        let root_flags = 0x65
            | if translation_only {
                INSTANCE_FLAG_TRANSLATION_ONLY
            } else {
                0
            };
        ConsoleInstanceLeaf {
            object_to_world: o2w,
            instance_id_and_mask: (custom_index & INSTANCE_CUSTOM_INDEX_MASK)
                | (u32::from(mask) << 24),
            contribution_and_flags: (sbt_offset & INSTANCE_SBT_OFFSET_MASK)
                | (u32::from(flags) << 24),
            child_root_and_flags: root_flags,
            child_blas_va_shr8: (blas_va >> 8) as u32,
            inv_translation: inv_t,
            inv_linear_3x3: inv,
            instance_index,
            parent_node_ptr: 0x45,
            child_quantization_word: BVH_DEFAULT_QUANTIZATION_WORD,
            reserved_7c: 0,
        }
    }

    fn build_tlas_bytes(hdr: &ConsoleTlasHeader, leaves: &[ConsoleInstanceLeaf]) -> Vec<u8> {
        let start = hdr.first_node_offset as usize;
        let total = start.max(CONSOLE_BVH_HEADER_SIZE) + leaves.len() * CONSOLE_INSTANCE_LEAF_SIZE;
        let mut buf = vec![0u8; total];
        buf[..CONSOLE_BVH_HEADER_SIZE].copy_from_slice(&encode_header(hdr));
        for (i, leaf) in leaves.iter().enumerate() {
            let off = start + i * CONSOLE_INSTANCE_LEAF_SIZE;
            buf[off..off + CONSOLE_INSTANCE_LEAF_SIZE].copy_from_slice(&encode_leaf(leaf));
        }
        buf
    }

    fn mat3_mul_f64(a: &[[f32; 3]; 3], b: &[[f32; 4]; 3]) -> [[f64; 3]; 3] {
        let mut out = [[0.0f64; 3]; 3];
        for r in 0..3 {
            for c in 0..3 {
                out[r][c] = f64::from(a[r][0]) * f64::from(b[0][c])
                    + f64::from(a[r][1]) * f64::from(b[1][c])
                    + f64::from(a[r][2]) * f64::from(b[2][c]);
            }
        }
        out
    }

    fn assert_near_identity(m: &[[f64; 3]; 3], eps: f64) {
        for r in 0..3 {
            for c in 0..3 {
                let want = if r == c { 1.0 } else { 0.0 };
                assert!(
                    (m[r][c] - want).abs() <= eps,
                    "expected ({r},{c}) ~ {want}, got {} (matrix {m:?})",
                    m[r][c]
                );
            }
        }
    }

    fn matrix_bits(m: &[[f32; 4]; 3]) -> [[u32; 4]; 3] {
        m.map(|row| row.map(f32::to_bits))
    }

    #[test]
    fn extracts_identity_translation_rotation_scale_and_general_transforms() {
        let blas_va = 0xda9b_6ec00u64;
        let host_blas_bda = 0x0000_0001_2345_0000u64;

        let identity = make_leaf_from_o2w(
            IDENTITY_TRANSFORM_3X4,
            0x00_1111,
            0xff,
            0x00_0001,
            0x00,
            blas_va,
            0,
            true,
        );
        let translation = make_leaf_from_o2w(
            [
                [1.0, 0.0, 0.0, 123.5],
                [0.0, 1.0, 0.0, -45.25],
                [0.0, 0.0, 1.0, 987.75],
            ],
            0x00_2222,
            0x40,
            0x00_0002,
            VK_GEOMETRY_INSTANCE_TRIANGLE_FACING_CULL_DISABLE_BIT_KHR,
            blas_va,
            1,
            true,
        );
        let (s, c) = (0.6f32.sin(), 0.6f32.cos());
        let rotation = make_leaf_from_o2w(
            [
                [c, -s, 0.0, 10.0],
                [s, c, 0.0, -20.0],
                [0.0, 0.0, 1.0, 30.0],
            ],
            0x00_3333,
            0x80,
            0x00_0003,
            VK_GEOMETRY_INSTANCE_TRIANGLE_FLIP_FACING_BIT_KHR,
            blas_va,
            2,
            false,
        );
        let scale_and_shear = make_leaf_from_o2w(
            [
                [2.5, 0.5, -0.25, -14.0],
                [0.0, -3.0, 1.25, 22.5],
                [0.5, 0.25, 4.0, 7.0],
            ],
            0xab_cdef,
            0x7f,
            0x56_789a,
            VK_GEOMETRY_INSTANCE_FORCE_OPAQUE_BIT_KHR
                | VK_GEOMETRY_INSTANCE_FORCE_NO_OPAQUE_BIT_KHR,
            blas_va,
            3,
            false,
        );

        let leaves = [identity, translation, rotation, scale_and_shear];
        let hdr = make_tlas_header(leaves.len() as u32, 0x100);
        let bytes = build_tlas_bytes(&hdr, &leaves);

        let extracted =
            extract_instances(&bytes, |va| (va == blas_va).then_some(host_blas_bda)).unwrap();
        assert_eq!(extracted.stats.total, 4);
        assert_eq!(extracted.stats.valid, 4);
        assert_eq!(extracted.stats.neutralized(), 0);
        assert_eq!(extracted.instances.len(), 4);

        for (leaf, inst) in leaves.iter().zip(&extracted.instances) {
            assert_eq!(inst.instanceCustomIndexAndMask, leaf.instance_id_and_mask);
            assert_eq!(
                inst.instanceShaderBindingTableRecordOffsetAndFlags,
                leaf.contribution_and_flags
            );
            assert_eq!(inst.accelerationStructureReference, host_blas_bda);
            assert_eq!(
                leaf.object_to_world_translation(),
                [
                    leaf.object_to_world[0][3],
                    leaf.object_to_world[1][3],
                    leaf.object_to_world[2][3],
                ]
            );

            let prod = mat3_mul_f64(&leaf.inv_linear_3x3, &inst.transform.matrix);
            assert_near_identity(&prod, 1e-5);

            for r in 0..3 {
                let got_t = inst.transform.matrix[r][3];
                let want_t = leaf.object_to_world[r][3];
                assert!(
                    (got_t - want_t).abs() < 1e-3,
                    "row {r} translation: got {got_t}, want {want_t}"
                );
            }
        }
    }

    #[test]
    fn f64_inversion_handles_high_dynamic_range_and_ill_conditioned_matrices() {
        let hdr_w2o = [[1e-25f32, 0.0, 0.0], [0.0, 1e-25, 0.0], [0.0, 0.0, 1e25]];
        assert_eq!(hdr_w2o[0][0] * hdr_w2o[1][1], 0.0);
        let composed = invert_and_compose_transform_3x4(&hdr_w2o, [5.0, -6.0, 7.0]).unwrap();
        assert!((composed[0][0] - 1e25).abs() / 1e25 < 1e-5);
        assert!((composed[1][1] - 1e25).abs() / 1e25 < 1e-5);
        assert!((composed[2][2] - 1e-25).abs() / 1e-25 < 1e-5);
        assert_eq!(
            [composed[0][3], composed[1][3], composed[2][3]],
            [5.0, -6.0, 7.0]
        );

        let ill_w2o = [
            [100_000.0f32, 100_000.0, 0.0],
            [100_000.0, 100_001.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        let inv_f64 = invert_world_to_object_3x3_f64(&ill_w2o).unwrap();
        let mut prod_f64 = [[0.0f64; 3]; 3];
        for r in 0..3 {
            for c in 0..3 {
                prod_f64[r][c] = f64::from(ill_w2o[r][0]) * inv_f64[0][c]
                    + f64::from(ill_w2o[r][1]) * inv_f64[1][c]
                    + f64::from(ill_w2o[r][2]) * inv_f64[2][c];
            }
        }
        assert_near_identity(&prod_f64, 1e-10);
        let inv_f32 = invert_and_compose_transform_3x4(&ill_w2o, [1.0, 2.0, 3.0]).unwrap();
        let prod_f32 = mat3_mul_f64(&ill_w2o, &inv_f32);
        assert_near_identity(&prod_f32, 2e-3);

        let dyadic_w2o = [
            [4096.0f32, 4096.0, 0.0],
            [4096.0, 4096.25, 0.0],
            [0.0, 0.0, 1.0],
        ];
        let dyadic_inv = invert_and_compose_transform_3x4(&dyadic_w2o, [-2.0, 4.0, -8.0]).unwrap();
        let dyadic_prod = mat3_mul_f64(&dyadic_w2o, &dyadic_inv);
        assert_near_identity(&dyadic_prod, 1e-6);
    }

    #[test]
    fn rejects_non_finite_in_every_matrix_and_translation_slot() {
        let bads = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
        let identity_3x3 = [[1.0f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        for &bad in &bads {
            for r in 0..3 {
                for c in 0..3 {
                    let mut m = identity_3x3;
                    m[r][c] = bad;
                    assert_eq!(
                        invert_world_to_object_3x3_f64(&m),
                        Err(TransformError::NonFinite)
                    );
                }
            }
            for axis in 0..3 {
                let mut t = [0.0f32; 3];
                t[axis] = bad;
                assert_eq!(
                    invert_and_compose_transform_3x4(&identity_3x3, t),
                    Err(TransformError::NonFinite)
                );
            }
        }
    }

    #[test]
    fn extract_instances_into_appends_to_existing_buffer() {
        let blas_va = 0x3000_0000u64;
        let leaf = make_leaf_from_o2w(
            [
                [-1.0, 0.0, 0.0, 4.0],
                [0.0, 1.0, 0.0, 5.0],
                [0.0, 0.0, 1.0, 6.0],
            ],
            0x42,
            0xff,
            0x07,
            0,
            blas_va,
            0,
            false,
        );
        let hdr = make_tlas_header(1, 0x80);
        let bytes = build_tlas_bytes(&hdr, &[leaf]);

        let mut out = vec![VkAccelerationStructureInstanceKHR {
            transform: VkTransformMatrixKHR {
                matrix: IDENTITY_TRANSFORM_3X4,
            },
            instanceCustomIndexAndMask: 0x0100_0001,
            instanceShaderBindingTableRecordOffsetAndFlags: 0,
            accelerationStructureReference: 0x9999_0000,
        }];
        let (_, stats) = extract_instances_into(&bytes, &mut out, |_| Some(0x8888_0000)).unwrap();
        assert_eq!(stats.total, 1);
        assert_eq!(stats.valid, 1);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].accelerationStructureReference, 0x9999_0000);
        assert_eq!(out[1].accelerationStructureReference, 0x8888_0000);
        assert_eq!(out[1].transform.matrix[0], [-1.0, 0.0, 0.0, 4.0]);
    }

    #[test]
    fn neutralizes_singular_nan_inf_subnormal_and_unmapped_instances() {
        let blas_va = 0xda9b_6ec00u64;
        let host_bda = 0x5555_0000u64;

        let mut base = make_leaf_from_o2w(
            IDENTITY_TRANSFORM_3X4,
            0x12_3456,
            0x40,
            0x00_0078,
            VK_GEOMETRY_INSTANCE_FORCE_OPAQUE_BIT_KHR,
            blas_va,
            0,
            false,
        );

        let mut zero_leaf = base;
        zero_leaf.inv_linear_3x3 = [[0.0; 3]; 3];

        let mut collinear_leaf = base;
        collinear_leaf.inv_linear_3x3 = [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]];

        let mut nan_leaf = base;
        nan_leaf.inv_linear_3x3[1][2] = f32::NAN;

        let mut inf_leaf = base;
        inf_leaf.inv_translation[0] = f32::INFINITY;

        let sub = f32::from_bits(1);
        let mut subnormal_leaf = base;
        subnormal_leaf.inv_linear_3x3 = [[sub, 0.0, 0.0], [0.0, sub, 0.0], [0.0, 0.0, sub]];

        let mut unmapped_leaf = base;
        unmapped_leaf.child_blas_va_shr8 = (0x00de_adbe_ef00u64 >> 8) as u32;

        let mut zero_mapped_leaf = base;
        zero_mapped_leaf.child_blas_va_shr8 = (0x00fa_ceb0_0c00u64 >> 8) as u32;

        let mut empty_blas_leaf = base;
        empty_blas_leaf.child_root_and_flags = INSTANCE_EMPTY_BLAS_ROOT;

        base.instance_id_and_mask &= INSTANCE_CUSTOM_INDEX_MASK;
        base.inv_linear_3x3 = [[0.0; 3]; 3];
        let inactive_mask_leaf = base;

        let leaves = [
            zero_leaf,
            collinear_leaf,
            nan_leaf,
            inf_leaf,
            subnormal_leaf,
            unmapped_leaf,
            zero_mapped_leaf,
            empty_blas_leaf,
            inactive_mask_leaf,
        ];
        let hdr = make_tlas_header(leaves.len() as u32, 0x180);
        let bytes = build_tlas_bytes(&hdr, &leaves);

        let mut queried_vas = Vec::new();
        let extracted = extract_instances(&bytes, |va| {
            queried_vas.push(va);
            if va == blas_va {
                Some(host_bda)
            } else if va == 0x00fa_ceb0_0c00u64 {
                Some(0)
            } else {
                None
            }
        })
        .unwrap();

        assert_eq!(queried_vas, vec![0x00de_adbe_ef00u64, 0x00fa_ceb0_0c00u64]);

        assert_eq!(
            extracted.stats,
            ExtractStats {
                total: 9,
                valid: 0,
                inactive_mask: 1,
                empty_blas: 1,
                unmapped_blas: 2,
                non_finite_transform: 2,
                singular_transform: 2,
                overflowing_transform: 1,
            }
        );
        assert_eq!(extracted.stats.neutralized(), 9);

        for (idx, inst) in extracted.instances.iter().enumerate() {
            assert_eq!(
                matrix_bits(&inst.transform.matrix),
                matrix_bits(&IDENTITY_TRANSFORM_3X4),
                "leaf {idx} transform must be IDENTITY_TRANSFORM_3X4"
            );
            assert_eq!(
                inst.instanceCustomIndexAndMask >> 24,
                0,
                "leaf {idx} mask must be 0"
            );
            assert_eq!(
                inst.instanceCustomIndexAndMask & INSTANCE_CUSTOM_INDEX_MASK,
                0x12_3456,
                "leaf {idx} custom index must be preserved"
            );
            assert_eq!(
                inst.instanceShaderBindingTableRecordOffsetAndFlags,
                0x00_0078 | (u32::from(VK_GEOMETRY_INSTANCE_FORCE_OPAQUE_BIT_KHR) << 24),
                "leaf {idx} SBT offset & flags must be preserved"
            );
            assert_eq!(
                inst.accelerationStructureReference, 0,
                "leaf {idx} BLAS ref must be 0"
            );
        }
    }

    #[test]
    fn bitfield_packing_translation_only_fast_path_and_non_zero_first_node_offset() {
        let blas_a = 0x1000_0100u64;
        let blas_b = 0x2000_0200u64;

        let mut leaf_a = make_leaf_from_o2w(
            [
                [1.0, 0.0, 0.0, -7.5],
                [0.0, 1.0, 0.0, 12.25],
                [0.0, 0.0, 1.0, 3.0],
            ],
            0x00ff_ffff,
            0xa5,
            0x00ab_cdef,
            0x0f,
            blas_a,
            0,
            true,
        );
        leaf_a.inv_linear_3x3 = [[0.0; 3]; 3];

        let leaf_b = make_leaf_from_o2w(
            IDENTITY_TRANSFORM_3X4,
            0x0000_0000,
            0x01,
            0x0000_0000,
            0x00,
            blas_b,
            1,
            true,
        );
        let hdr = make_tlas_header(2, 0x280);
        let bytes = build_tlas_bytes(&hdr, &[leaf_a, leaf_b]);

        let extracted = extract_instances(&bytes, |va| match va {
            v if v == blas_a => Some(0xaaaa_0000),
            v if v == blas_b => Some(0xbbbb_0000),
            _ => None,
        })
        .unwrap();
        assert_eq!(extracted.header.first_node_offset, 0x280);
        assert_eq!(extracted.stats.valid, 2);
        assert_eq!(
            extracted.instances[0].transform.matrix[0],
            [1.0, 0.0, 0.0, -7.5]
        );
        assert_eq!(
            extracted.instances[0].transform.matrix[1],
            [0.0, 1.0, 0.0, 12.25]
        );
        assert_eq!(
            extracted.instances[0].transform.matrix[2],
            [0.0, 0.0, 1.0, 3.0]
        );
        assert_eq!(
            extracted.instances[0].instanceCustomIndexAndMask,
            0xa5ff_ffff
        );
        assert_eq!(
            extracted.instances[0].instanceShaderBindingTableRecordOffsetAndFlags,
            0x0fab_cdef
        );
        assert_eq!(
            extracted.instances[0].accelerationStructureReference,
            0xaaaa_0000
        );
        assert_eq!(
            extracted.instances[1].instanceCustomIndexAndMask,
            0x0100_0000
        );
        assert_eq!(
            extracted.instances[1].instanceShaderBindingTableRecordOffsetAndFlags,
            0x0000_0000
        );
        assert_eq!(
            extracted.instances[1].accelerationStructureReference,
            0xbbbb_0000
        );
    }
}
