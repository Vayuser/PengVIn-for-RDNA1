//! The title emits placeholder TLAS instances with all-zero `3×4` transforms; invalid ones become inactive (identity, `mask = 0`,
//! reference 0) to satisfy `VUID-VkTransformMatrixKHR-matrix-03799`, matching the guest software traversal on RDNA4.

use crate::host_rt::kernels::REMAP_ROW_LEFT;
use crate::host_rt::types::hash_u64;
use crate::vk::ffi::VkAccelerationStructureInstanceKHR;

pub const IDENTITY_TRANSFORM_3X4: [[f32; 4]; 3] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

/// Keeps `instanceCustomIndex` and clears the 8-bit `mask` (bits `[31:24]`) of `instanceCustomIndexAndMask`.
pub const INSTANCE_CUSTOM_INDEX_MASK: u32 = 0x00FF_FFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransformViolation {
    NonFiniteElement,
    Singular,
    OverflowingDeterminant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FilterStats {
    pub total: usize,
    pub valid: usize,
    pub non_finite: usize,
    pub singular: usize,
    pub overflowing_determinant: usize,
}

impl FilterStats {
    #[inline]
    pub const fn filtered(self) -> usize {
        self.non_finite + self.singular + self.overflowing_determinant
    }
}

/// Computed in `f64` to avoid spurious `f32` underflow (uniform `1e-15` scale) or intermediate overflow on mixed-scale axes.
#[inline]
pub fn determinant_3x3_f64(matrix: &[[f32; 4]; 3]) -> f64 {
    let a = f64::from(matrix[0][0]);
    let b = f64::from(matrix[0][1]);
    let c = f64::from(matrix[0][2]);
    let d = f64::from(matrix[1][0]);
    let e = f64::from(matrix[1][1]);
    let f = f64::from(matrix[1][2]);
    let g = f64::from(matrix[2][0]);
    let h = f64::from(matrix[2][1]);
    let i = f64::from(matrix[2][2]);

    a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
}

#[inline]
pub fn check_transform_3x4(matrix: &[[f32; 4]; 3]) -> Result<f64, TransformViolation> {
    for row in matrix {
        for &v in row {
            if !v.is_finite() {
                return Err(TransformViolation::NonFiniteElement);
            }
        }
    }

    let det = determinant_3x3_f64(matrix);
    if !det.is_finite() || !(det as f32).is_finite() {
        return Err(TransformViolation::OverflowingDeterminant);
    }
    if det == 0.0 {
        return Err(TransformViolation::Singular);
    }
    Ok(det)
}

#[inline]
pub fn is_valid_transform_3x4(matrix: &[[f32; 4]; 3]) -> bool {
    check_transform_3x4(matrix).is_ok()
}

#[inline]
pub fn sanitize_transform_3x4(matrix: &mut [[f32; 4]; 3]) -> Option<TransformViolation> {
    match check_transform_3x4(matrix) {
        Ok(_) => None,
        Err(violation) => {
            *matrix = IDENTITY_TRANSFORM_3X4;
            Some(violation)
        }
    }
}

#[inline]
pub fn sanitize_instance(
    instance: &mut VkAccelerationStructureInstanceKHR,
) -> Option<TransformViolation> {
    let violation = sanitize_transform_3x4(&mut instance.transform.matrix)?;
    instance.instanceCustomIndexAndMask &= INSTANCE_CUSTOM_INDEX_MASK;
    instance.accelerationStructureReference = 0;
    Some(violation)
}

pub fn sanitize_instances(instances: &mut [VkAccelerationStructureInstanceKHR]) -> FilterStats {
    let mut stats = FilterStats {
        total: instances.len(),
        ..FilterStats::default()
    };
    for instance in instances {
        match sanitize_instance(instance) {
            None => stats.valid += 1,
            Some(TransformViolation::NonFiniteElement) => stats.non_finite += 1,
            Some(TransformViolation::Singular) => stats.singular += 1,
            Some(TransformViolation::OverflowingDeterminant) => {
                stats.overflowing_determinant += 1;
            }
        }
    }
    stats
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ResolveStats {
    pub resolved: u32,
    pub misses: u32,
    pub sanitized: u32,
    pub missing: u32,
    pub first_missing: Option<(u32, u64)>,
    pub left_named: u32,
}

/// CPU reference of `kernels::remap_instances_spirv`; with `passthrough_unmapped`, addresses missing from the redirect table pass through.
pub fn cpu_resolve_instances(
    src: &[[u8; 64]],
    redirect_table: &[[u64; 2]],
    passthrough_unmapped: bool,
) -> (Vec<[u8; 64]>, ResolveStats) {
    let mut out = Vec::with_capacity(src.len());
    let mut stats = ResolveStats::default();
    let mask = if redirect_table.is_empty() {
        0
    } else {
        debug_assert!(redirect_table.len().is_power_of_two());
        (redirect_table.len() as u32) - 1
    };

    for (index, raw) in src.iter().enumerate() {
        let mut dst = *raw;
        let mut xfm = [[0.0f32; 4]; 3];
        for (r, row) in xfm.iter_mut().enumerate() {
            for (c, slot) in row.iter_mut().enumerate() {
                let off = (r * 4 + c) * 4;
                *slot = f32::from_le_bytes(raw[off..off + 4].try_into().unwrap());
            }
        }
        let d12 = u32::from_le_bytes(raw[48..52].try_into().unwrap());
        let d13 = u32::from_le_bytes(raw[52..56].try_into().unwrap());
        let c_va = u64::from_le_bytes(raw[56..64].try_into().unwrap());

        if !is_valid_transform_3x4(&xfm) {
            for (r, row) in IDENTITY_TRANSFORM_3X4.iter().enumerate() {
                for (c, &v) in row.iter().enumerate() {
                    let off = (r * 4 + c) * 4;
                    dst[off..off + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
            dst[48..52].copy_from_slice(&(d12 & INSTANCE_CUSTOM_INDEX_MASK).to_le_bytes());
            dst[52..56].copy_from_slice(&d13.to_le_bytes());
            dst[56..64].copy_from_slice(&0u64.to_le_bytes());
            stats.sanitized += 1;
            out.push(dst);
            continue;
        }

        if c_va == 0 {
            dst[48..52].copy_from_slice(&(d12 & INSTANCE_CUSTOM_INDEX_MASK).to_le_bytes());
            dst[56..64].copy_from_slice(&0u64.to_le_bytes());
            out.push(dst);
            continue;
        }

        let mut mapped = None;
        if !redirect_table.is_empty() {
            let base = hash_u64(c_va);
            for step in 0..128u32 {
                let slot = (base.wrapping_add(step) & mask) as usize;
                let entry = redirect_table[slot];
                if entry[0] == 0 {
                    break;
                }
                if entry[0] == c_va {
                    mapped = Some(entry[1]);
                    break;
                }
            }
        }

        if let Some(row) = mapped {
            let host_bda = row & !REMAP_ROW_LEFT;
            dst[56..64].copy_from_slice(&host_bda.to_le_bytes());
            stats.resolved += 1;
            if row & REMAP_ROW_LEFT != 0 && d12 >> 24 != 0 {
                stats.left_named += 1;
            }
        } else if passthrough_unmapped {
            dst[56..64].copy_from_slice(&c_va.to_le_bytes());
            stats.resolved += 1;
        } else {
            dst[48..52].copy_from_slice(&(d12 & INSTANCE_CUSTOM_INDEX_MASK).to_le_bytes());
            dst[56..64].copy_from_slice(&0u64.to_le_bytes());
            stats.misses += 1;
            if d12 >> 24 != 0 {
                stats.missing += 1;
                stats.first_missing.get_or_insert((index as u32, c_va));
            }
        }
        out.push(dst);
    }

    (out, stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vk::ffi::VkTransformMatrixKHR;

    fn make_instance(
        matrix: [[f32; 4]; 3],
        custom_index: u32,
        mask: u8,
        sbt_and_flags: u32,
        blas_ref: u64,
    ) -> VkAccelerationStructureInstanceKHR {
        VkAccelerationStructureInstanceKHR {
            transform: VkTransformMatrixKHR { matrix },
            instanceCustomIndexAndMask: (custom_index & INSTANCE_CUSTOM_INDEX_MASK)
                | (u32::from(mask) << 24),
            instanceShaderBindingTableRecordOffsetAndFlags: sbt_and_flags,
            accelerationStructureReference: blas_ref,
        }
    }

    fn matrix_bits(m: &[[f32; 4]; 3]) -> [[u32; 4]; 3] {
        m.map(|row| row.map(f32::to_bits))
    }

    #[test]
    fn accepts_identity_rotation_reflection_and_translations() {
        assert_eq!(check_transform_3x4(&IDENTITY_TRANSFORM_3X4), Ok(1.0));
        assert!(is_valid_transform_3x4(&IDENTITY_TRANSFORM_3X4));

        let rot_z_90 = [
            [0.0, -1.0, 0.0, 123.5],
            [1.0, 0.0, 0.0, -456.25],
            [0.0, 0.0, 1.0, 789.0],
        ];
        assert_eq!(check_transform_3x4(&rot_z_90), Ok(1.0));

        let (s, c) = (0.7f32.sin(), 0.7f32.cos());
        let rot_y = [[c, 0.0, s, 1e12], [0.0, 1.0, 0.0, -1e12], [-s, 0.0, c, 0.0]];
        let det = check_transform_3x4(&rot_y).expect("rotation must be valid");
        assert!((det - 1.0).abs() < 1e-6, "expected det ~ 1.0, got {det}");

        let reflect = [
            [-1.0, 0.0, 0.0, 10.0],
            [0.0, 1.0, 0.0, -20.0],
            [0.0, 0.0, 1.0, 30.0],
        ];
        assert_eq!(check_transform_3x4(&reflect), Ok(-1.0));

        let neg_zero = [
            [1.0, -0.0, 0.0, -0.0],
            [-0.0, 1.0, -0.0, 5.0],
            [0.0, -0.0, 1.0, -0.0],
        ];
        assert_eq!(check_transform_3x4(&neg_zero), Ok(1.0));
    }

    #[test]
    fn accepts_uniform_non_uniform_shear_tiny_and_large_valid_scales() {
        let uniform = [
            [2.5, 0.0, 0.0, 0.0],
            [0.0, 2.5, 0.0, 0.0],
            [0.0, 0.0, 2.5, 0.0],
        ];
        assert_eq!(check_transform_3x4(&uniform), Ok(15.625));

        let non_uniform_shear = [
            [2.0, 1.5, -0.25, 3.0],
            [0.0, -3.0, 4.0, -7.0],
            [0.0, 0.0, 0.5, 11.0],
        ];
        assert_eq!(check_transform_3x4(&non_uniform_shear), Ok(-3.0));

        let tiny_1e15 = [
            [1e-15, 0.0, 0.0, 1.0],
            [0.0, 1e-15, 0.0, 2.0],
            [0.0, 0.0, 1e-15, 3.0],
        ];
        let det_1e15 = check_transform_3x4(&tiny_1e15).expect("1e-15 scale must be valid");
        assert!(det_1e15 > 0.0 && det_1e15.is_finite());

        let tiny_1e20 = [
            [1e-20, 0.0, 0.0, 0.0],
            [0.0, 1e-20, 0.0, 0.0],
            [0.0, 0.0, 1e-20, 0.0],
        ];
        assert_eq!((1e-20f32 * 1e-20f32) * 1e-20f32, 0.0);
        assert!(is_valid_transform_3x4(&tiny_1e20));

        let sub = f32::from_bits(1);
        let subnormal_diag = [
            [sub, 0.0, 0.0, 0.0],
            [0.0, sub, 0.0, 0.0],
            [0.0, 0.0, sub, 0.0],
        ];
        assert!(is_valid_transform_3x4(&subnormal_diag));

        let large_1e6 = [
            [1e6, 0.0, 0.0, 0.0],
            [0.0, 1e6, 0.0, 0.0],
            [0.0, 0.0, 1e6, 0.0],
        ];
        assert_eq!(check_transform_3x4(&large_1e6), Ok(1e18));

        let large_1e12 = [
            [1e12, 0.0, 0.0, 0.0],
            [0.0, 1e12, 0.0, 0.0],
            [0.0, 0.0, 1e12, 0.0],
        ];
        assert!(is_valid_transform_3x4(&large_1e12));

        let mixed_scale = [
            [1e20, 0.0, 0.0, 0.0],
            [0.0, 1e20, 0.0, 0.0],
            [0.0, 0.0, 1e-30, 0.0],
        ];
        let det_mixed = check_transform_3x4(&mixed_scale).expect("mixed scale det=1e10 is valid");
        assert!((det_mixed - 1e10).abs() / 1e10 < 1e-5);
    }

    #[test]
    fn rejects_all_zero_zero_rows_zero_columns_and_dependent_rows() {
        let zeros = [[0.0; 4]; 3];
        assert_eq!(
            check_transform_3x4(&zeros),
            Err(TransformViolation::Singular)
        );
        assert!(!is_valid_transform_3x4(&zeros));

        for zero_row in 0..3 {
            let mut m = IDENTITY_TRANSFORM_3X4;
            m[0][3] = 10.0;
            m[1][3] = 20.0;
            m[2][3] = 30.0;
            m[zero_row][0] = 0.0;
            m[zero_row][1] = 0.0;
            m[zero_row][2] = 0.0;
            assert_eq!(
                check_transform_3x4(&m),
                Err(TransformViolation::Singular),
                "zero row {zero_row}"
            );
        }

        for zero_col in 0..3 {
            let mut m = IDENTITY_TRANSFORM_3X4;
            for row in &mut m {
                row[zero_col] = 0.0;
            }
            assert_eq!(
                check_transform_3x4(&m),
                Err(TransformViolation::Singular),
                "zero col {zero_col}"
            );
        }

        for (src, dst) in [(0, 1), (0, 2), (1, 2)] {
            let mut m = [
                [1.0, 2.0, 3.0, 4.0],
                [5.0, 6.0, 7.0, 8.0],
                [9.0, 10.0, 12.0, 13.0],
            ];
            m[dst] = m[src];
            assert_eq!(
                check_transform_3x4(&m),
                Err(TransformViolation::Singular),
                "duplicate rows {src} and {dst}"
            );
        }

        let rank1 = [
            [1.0, -2.0, 4.0, 0.5],
            [2.0, -4.0, 8.0, 1.5],
            [-3.0, 6.0, -12.0, 2.5],
        ];
        assert_eq!(
            check_transform_3x4(&rank1),
            Err(TransformViolation::Singular)
        );

        let rank2 = [
            [1.0, 2.0, 3.0, 100.0],
            [4.0, 5.0, 6.0, 200.0],
            [7.0, 8.0, 9.0, 300.0],
        ];
        assert_eq!(
            check_transform_3x4(&rank2),
            Err(TransformViolation::Singular)
        );

        let rank2_sum = [
            [1.5, -2.25, 4.0, 0.0],
            [-0.5, 0.75, -1.25, 0.0],
            [1.0, -1.5, 2.75, 0.0],
        ];
        assert_eq!(
            check_transform_3x4(&rank2_sum),
            Err(TransformViolation::Singular)
        );
    }

    #[test]
    fn rejects_nan_and_infinities_in_all_12_positions() {
        let bad_values = [
            f32::NAN,
            -f32::NAN,
            f32::from_bits(0x7f80_0001),
            f32::INFINITY,
            f32::NEG_INFINITY,
        ];
        for &bad in &bad_values {
            for r in 0..3 {
                for c in 0..4 {
                    let mut m = IDENTITY_TRANSFORM_3X4;
                    m[r][c] = bad;
                    assert_eq!(
                        check_transform_3x4(&m),
                        Err(TransformViolation::NonFiniteElement),
                        "expected NonFiniteElement for {bad:?} at ({r}, {c})"
                    );
                    assert!(!is_valid_transform_3x4(&m));
                }
            }
        }

        let mut singular_and_nan = [[0.0; 4]; 3];
        singular_and_nan[2][3] = f32::NAN;
        assert_eq!(
            check_transform_3x4(&singular_and_nan),
            Err(TransformViolation::NonFiniteElement)
        );
    }

    #[test]
    fn rejects_overflow_to_inf_determinant() {
        let pos_overflow = [
            [1e20, 0.0, 0.0, 0.0],
            [0.0, 1e20, 0.0, 0.0],
            [0.0, 0.0, 1e20, 0.0],
        ];
        assert_eq!(
            check_transform_3x4(&pos_overflow),
            Err(TransformViolation::OverflowingDeterminant)
        );

        let neg_overflow = [
            [-1e20, 0.0, 0.0, 0.0],
            [0.0, 1e20, 0.0, 0.0],
            [0.0, 0.0, 1e20, 0.0],
        ];
        assert_eq!(
            check_transform_3x4(&neg_overflow),
            Err(TransformViolation::OverflowingDeterminant)
        );

        let max_diag = [
            [f32::MAX, 0.0, 0.0, 0.0],
            [0.0, f32::MAX, 0.0, 0.0],
            [0.0, 0.0, f32::MAX, 0.0],
        ];
        assert_eq!(
            check_transform_3x4(&max_diag),
            Err(TransformViolation::OverflowingDeterminant)
        );

        let non_diag_overflow = [
            [0.0, 1e20, 0.0, 0.0],
            [0.0, 0.0, 1e20, 0.0],
            [1e20, 0.0, 0.0, 0.0],
        ];
        assert_eq!(
            check_transform_3x4(&non_diag_overflow),
            Err(TransformViolation::OverflowingDeterminant)
        );
    }

    #[test]
    fn sanitize_transform_rewrites_invalid_and_preserves_valid() {
        let valid_orig = [
            [0.0, -2.0, 0.0, 12.5],
            [3.0, 0.0, 0.0, -4.25],
            [0.0, 0.0, 0.5, -0.0],
        ];
        let mut m = valid_orig;
        assert_eq!(sanitize_transform_3x4(&mut m), None);
        assert_eq!(matrix_bits(&m), matrix_bits(&valid_orig));

        let mut bad_translation = IDENTITY_TRANSFORM_3X4;
        bad_translation[1][3] = f32::INFINITY;
        assert_eq!(
            sanitize_transform_3x4(&mut bad_translation),
            Some(TransformViolation::NonFiniteElement)
        );
        assert_eq!(
            matrix_bits(&bad_translation),
            matrix_bits(&IDENTITY_TRANSFORM_3X4)
        );
        assert!(is_valid_transform_3x4(&bad_translation));
    }

    #[test]
    fn sanitize_instance_applies_889_inactive_rule_and_is_idempotent() {
        let mut placeholder = make_instance(
            [[0.0; 4]; 3],
            0x0012_3456,
            0x40,
            0x0300_0078,
            0xffff_8001_c4b1_c600,
        );
        assert_eq!(
            sanitize_instance(&mut placeholder),
            Some(TransformViolation::Singular)
        );
        assert_eq!(
            matrix_bits(&placeholder.transform.matrix),
            matrix_bits(&IDENTITY_TRANSFORM_3X4)
        );
        assert_eq!(
            placeholder.instanceCustomIndexAndMask >> 24,
            0,
            "mask must be 0"
        );
        assert_eq!(
            placeholder.instanceCustomIndexAndMask & INSTANCE_CUSTOM_INDEX_MASK,
            0x0012_3456,
            "instanceCustomIndex must be preserved"
        );
        assert_eq!(
            placeholder.instanceShaderBindingTableRecordOffsetAndFlags, 0x0300_0078,
            "SBT offset and flags must be preserved"
        );
        assert_eq!(placeholder.accelerationStructureReference, 0);

        let after_first = placeholder;
        assert_eq!(sanitize_instance(&mut placeholder), None);
        assert_eq!(
            matrix_bits(&placeholder.transform.matrix),
            matrix_bits(&after_first.transform.matrix)
        );
        assert_eq!(
            placeholder.instanceCustomIndexAndMask,
            after_first.instanceCustomIndexAndMask
        );
        assert_eq!(
            placeholder.instanceShaderBindingTableRecordOffsetAndFlags,
            after_first.instanceShaderBindingTableRecordOffsetAndFlags
        );
        assert_eq!(
            placeholder.accelerationStructureReference,
            after_first.accelerationStructureReference
        );

        let mut already_masked_bad = make_instance([[0.0; 4]; 3], 0x0000_0055, 0, 0x01, 0);
        assert_eq!(
            sanitize_instance(&mut already_masked_bad),
            Some(TransformViolation::Singular)
        );
        assert_eq!(
            matrix_bits(&already_masked_bad.transform.matrix),
            matrix_bits(&IDENTITY_TRANSFORM_3X4)
        );
        assert_eq!(already_masked_bad.instanceCustomIndexAndMask, 0x0000_0055);
        assert_eq!(already_masked_bad.accelerationStructureReference, 0);

        let valid_matrix = [
            [1.0, 0.0, 0.0, -42.5],
            [0.0, 0.0, -1.0, 17.25],
            [0.0, 1.0, 0.0, -0.0],
        ];
        let mut valid = make_instance(
            valid_matrix,
            0x00ab_cdef,
            0xff,
            0x0500_1234,
            0x0000_000d_a9b6_ec00,
        );
        assert_eq!(sanitize_instance(&mut valid), None);
        assert_eq!(
            matrix_bits(&valid.transform.matrix),
            matrix_bits(&valid_matrix)
        );
        assert_eq!(valid.instanceCustomIndexAndMask, 0xffab_cdef);
        assert_eq!(
            valid.instanceShaderBindingTableRecordOffsetAndFlags,
            0x0500_1234
        );
        assert_eq!(valid.accelerationStructureReference, 0x0000_000d_a9b6_ec00);
    }

    #[test]
    fn sanitize_instances_batch_counts_and_neutralizes_mixed_slice() {
        assert_eq!(sanitize_instances(&mut []), FilterStats::default());

        let valid_a = make_instance(IDENTITY_TRANSFORM_3X4, 1, 0xff, 0x10, 0x1000);
        let singular = make_instance([[0.0; 4]; 3], 2, 0x40, 0x20, 0x2000);
        let mut nan_m = IDENTITY_TRANSFORM_3X4;
        nan_m[0][3] = f32::NAN;
        let non_finite = make_instance(nan_m, 3, 0x80, 0x30, 0x3000);
        let overflow = make_instance(
            [
                [1e20, 0.0, 0.0, 0.0],
                [0.0, 1e20, 0.0, 0.0],
                [0.0, 0.0, 1e20, 0.0],
            ],
            4,
            0x01,
            0x40,
            0x4000,
        );
        let valid_b = make_instance(
            [
                [0.5, 0.0, 0.0, 9.0],
                [0.0, -0.5, 0.0, -8.0],
                [0.0, 0.0, 0.5, 7.0],
            ],
            5,
            0x7f,
            0x50,
            0x5000,
        );

        let mut batch = [valid_a, singular, non_finite, overflow, valid_b];
        let stats = sanitize_instances(&mut batch);
        assert_eq!(
            stats,
            FilterStats {
                total: 5,
                valid: 2,
                non_finite: 1,
                singular: 1,
                overflowing_determinant: 1,
            }
        );
        assert_eq!(stats.filtered(), 3);

        assert_eq!(batch[0].accelerationStructureReference, 0x1000);
        assert_eq!(batch[0].instanceCustomIndexAndMask >> 24, 0xff);
        assert_eq!(batch[4].accelerationStructureReference, 0x5000);
        assert_eq!(batch[4].instanceCustomIndexAndMask >> 24, 0x7f);

        for idx in [1, 2, 3] {
            assert_eq!(
                matrix_bits(&batch[idx].transform.matrix),
                matrix_bits(&IDENTITY_TRANSFORM_3X4),
                "batch[{idx}] transform"
            );
            assert_eq!(
                batch[idx].instanceCustomIndexAndMask >> 24,
                0,
                "batch[{idx}] mask"
            );
            assert_eq!(
                batch[idx].accelerationStructureReference, 0,
                "batch[{idx}] blas ref"
            );
        }

        let second = sanitize_instances(&mut batch);
        assert_eq!(
            second,
            FilterStats {
                total: 5,
                valid: 5,
                non_finite: 0,
                singular: 0,
                overflowing_determinant: 0,
            }
        );
        assert_eq!(second.filtered(), 0);
    }
}
