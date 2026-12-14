//! Swizzle patterns of the console GPU (RB+, GFX10.3) for each mode and
//! element size, and for the pipe and bank XOR modes each pipe
//! configuration. Generated from Mesa's addrlib
//! (`src/amd/addrlib/src/gfx10/gfx10SwizzlePattern.h`) by
//! `texture/generate.rs`: do not edit. addrlib carries this notice:
//!
//! Copyright (C) 2007-2026 Advanced Micro Devices, Inc. All rights reserved.
//! SPDX-License-Identifier: MIT
//!
//! Permission is hereby granted, free of charge, to any person obtaining a
//! copy of this software and associated documentation files (the
//! "Software"), to deal in the Software without restriction, including
//! without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to permit
//! persons to whom the Software is furnished to do so, subject to the
//! following conditions: the above copyright notice and this permission
//! notice shall be included in all copies or substantial portions of the
//! Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! EXPRESS OR IMPLIED.

use super::{Pattern, Pipes, Swizzle, x, y, z};

pub(super) const PATTERNS: &[Pattern] = &[
    // GFX10_SW_256_S_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_256_S @ RbPlus
    Pattern { swizzle: Swizzle(1), thick: false, gfx11: false, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3)]
    },
    // GFX10_SW_256_S_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_256_S @ RbPlus
    Pattern { swizzle: Swizzle(1), thick: false, gfx11: false, pipes: None, element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3)]
    },
    // GFX10_SW_256_S_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_256_S @ RbPlus
    Pattern { swizzle: Swizzle(1), thick: false, gfx11: false, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2)]
    },
    // GFX10_SW_256_S_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_256_S @ RbPlus
    Pattern { swizzle: Swizzle(1), thick: false, gfx11: false, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2)]
    },
    // GFX10_SW_256_S_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_256_S @ RbPlus
    Pattern { swizzle: Swizzle(1), thick: false, gfx11: false, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1)]
    },
    // GFX10_SW_256_D_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_256_D @ RbPlus
    Pattern { swizzle: Swizzle(2), thick: false, gfx11: false, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3)]
    },
    // GFX10_SW_256_D_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_256_D @ RbPlus
    Pattern { swizzle: Swizzle(2), thick: false, gfx11: false, pipes: None, element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3)]
    },
    // GFX10_SW_256_D_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_256_D @ RbPlus
    Pattern { swizzle: Swizzle(2), thick: false, gfx11: false, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2)]
    },
    // GFX10_SW_256_D_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_256_D @ RbPlus
    Pattern { swizzle: Swizzle(2), thick: false, gfx11: false, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1)]
    },
    // GFX10_SW_256_D_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_256_D @ RbPlus
    Pattern { swizzle: Swizzle(2), thick: false, gfx11: false, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1)]
    },
    // GFX10_SW_4K_S_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_4K_S @ RbPlus
    Pattern { swizzle: Swizzle(5), thick: false, gfx11: false, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_4K_S_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_4K_S @ RbPlus
    Pattern { swizzle: Swizzle(5), thick: false, gfx11: false, pipes: None, element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5)]
    },
    // GFX10_SW_4K_S_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_4K_S @ RbPlus
    Pattern { swizzle: Swizzle(5), thick: false, gfx11: false, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3), x(3), y(4), x(4)]
    },
    // GFX10_SW_4K_S_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_4K_S @ RbPlus
    Pattern { swizzle: Swizzle(5), thick: false, gfx11: false, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2), x(3), y(3), x(4)]
    },
    // GFX10_SW_4K_S_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_4K_S @ RbPlus
    Pattern { swizzle: Swizzle(5), thick: false, gfx11: false, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_4K_D_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_4K_D @ RbPlus
    Pattern { swizzle: Swizzle(6), thick: false, gfx11: false, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_4K_D_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_4K_D @ RbPlus
    Pattern { swizzle: Swizzle(6), thick: false, gfx11: false, pipes: None, element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5)]
    },
    // GFX10_SW_4K_D_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_4K_D @ RbPlus
    Pattern { swizzle: Swizzle(6), thick: false, gfx11: false, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3), x(3), y(4), x(4)]
    },
    // GFX10_SW_4K_D_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_4K_D @ RbPlus
    Pattern { swizzle: Swizzle(6), thick: false, gfx11: false, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3), x(4)]
    },
    // GFX10_SW_4K_D_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_4K_D @ RbPlus
    Pattern { swizzle: Swizzle(6), thick: false, gfx11: false, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_S_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_S @ RbPlus
    Pattern { swizzle: Swizzle(9), thick: false, gfx11: false, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_S @ RbPlus
    Pattern { swizzle: Swizzle(9), thick: false, gfx11: false, pipes: None, element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_S @ RbPlus
    Pattern { swizzle: Swizzle(9), thick: false, gfx11: false, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_S @ RbPlus
    Pattern { swizzle: Swizzle(9), thick: false, gfx11: false, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_S @ RbPlus
    Pattern { swizzle: Swizzle(9), thick: false, gfx11: false, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_D @ RbPlus
    Pattern { swizzle: Swizzle(10), thick: false, gfx11: false, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_D @ RbPlus
    Pattern { swizzle: Swizzle(10), thick: false, gfx11: false, pipes: None, element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_D @ RbPlus
    Pattern { swizzle: Swizzle(10), thick: false, gfx11: false, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_D @ RbPlus
    Pattern { swizzle: Swizzle(10), thick: false, gfx11: false, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_D @ RbPlus
    Pattern { swizzle: Swizzle(10), thick: false, gfx11: false, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_4K_S3_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_4K_S3 @ RbPlus
    Pattern { swizzle: Swizzle(5), thick: true, gfx11: false, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_4K_S3 @ RbPlus
    Pattern { swizzle: Swizzle(5), thick: true, gfx11: false, pipes: None, element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_4K_S3 @ RbPlus
    Pattern { swizzle: Swizzle(5), thick: true, gfx11: false, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2), y(3)]
    },
    // GFX10_SW_4K_S3_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_4K_S3 @ RbPlus
    Pattern { swizzle: Swizzle(5), thick: true, gfx11: false, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_4K_S3 @ RbPlus
    Pattern { swizzle: Swizzle(5), thick: true, gfx11: false, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2), y(2)]
    },
    // GFX10_SW_64K_S3_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_S3 @ RbPlus
    Pattern { swizzle: Swizzle(9), thick: true, gfx11: false, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_S3 @ RbPlus
    Pattern { swizzle: Swizzle(9), thick: true, gfx11: false, pipes: None, element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_S3 @ RbPlus
    Pattern { swizzle: Swizzle(9), thick: true, gfx11: false, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_S3 @ RbPlus
    Pattern { swizzle: Swizzle(9), thick: true, gfx11: false, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_S3 @ RbPlus
    Pattern { swizzle: Swizzle(9), thick: true, gfx11: false, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), x(4) | y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(4), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), x(3) | y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(3), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), x(2) | y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), x(4) | y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(4), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), x(3) | y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(3), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), x(2) | y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(4), x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(3), x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(4), x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(3), x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(5), x(3) | y(4), y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(4), x(2) | y(4), x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(4), x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(3), x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(5), x(3) | y(4), y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(4), x(2) | y(4), x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7), x(4) | y(7), y(5) | x(6), x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), y(4) | x(6), x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(6), x(3) | y(6), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(6), x(3) | y(5), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(5), x(2) | y(5), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(5), x(3) | y(4), y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(4), x(2) | y(4), x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7), x(4) | y(7), y(5) | x(6), x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), y(4) | x(6), x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(6), x(3) | y(6), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(6), x(3) | y(5), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(5), x(2) | y(5), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4), x(4), y(5) | x(7), x(5) | y(7), x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4) | x(7), x(5) | y(6), y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3), x(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2), x(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7), x(4) | y(7), y(5) | x(6), x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), y(4) | x(6), x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(6), x(3) | y(6), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(6), x(3) | y(5), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(5), x(2) | y(5), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4), x(4), y(5) | x(7), x(5) | y(7), x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4) | x(7), x(5) | y(6), y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3), x(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2), x(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4), x(4), y(5), x(5), y(6) | x(7), x(6) | y(7), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5) | x(7), x(6) | y(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5) | x(6), x(5) | y(6), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2), x(3), y(3), x(4), y(4) | x(6), x(5) | y(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2), x(2), y(3), x(3), y(4) | x(5), x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4), x(4), y(5) | x(7), x(5) | y(7), x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4) | x(7), x(5) | y(6), y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3), x(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2), x(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4), x(4), y(5), x(5), y(6) | x(7), x(6) | y(7), y(7), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5) | x(7), x(6) | y(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5) | x(6), x(5) | y(6), y(6), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2), x(3), y(3), x(4), y(4) | x(6), x(5) | y(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_T_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_64K_S_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2), x(2), y(3), x(3), y(4) | x(5), x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), x(4) | y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(4), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), x(3) | y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(3), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), x(2) | y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), x(4) | y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(4), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), x(3) | y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(3), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), x(2) | y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(4), x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(3), x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(4), x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(3), x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(5), x(3) | y(4), y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(4), x(2) | y(4), x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(4), x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(3), x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(5), x(3) | y(4), y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(4), x(2) | y(4), x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(7), x(4) | y(7), y(5) | x(6), x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), y(4) | x(6), x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(6), x(3) | y(6), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(6), x(3) | y(5), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(5), x(2) | y(5), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(5), x(3) | y(4), y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(4), x(2) | y(4), x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(7), x(4) | y(7), y(5) | x(6), x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), y(4) | x(6), x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(6), x(3) | y(6), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(6), x(3) | y(5), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(5), x(2) | y(5), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4), x(4), y(5) | x(7), x(5) | y(7), x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4) | x(7), x(5) | y(6), y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3), x(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(7), x(4) | y(7), y(5) | x(6), x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), y(4) | x(6), x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(6), x(3) | y(6), y(4) | x(5), x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(6), x(3) | y(5), y(3) | x(5), x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(5), x(2) | y(5), y(3) | x(4), x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4), x(4), y(5) | x(7), x(5) | y(7), x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4) | x(7), x(5) | y(6), y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3), x(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4), x(4), y(5), x(5), y(6) | x(7), x(6) | y(7), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5) | x(7), x(6) | y(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3), x(3), y(4), x(4), y(5) | x(6), x(5) | y(6), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3), x(4), y(4) | x(6), x(5) | y(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3), x(3), y(4) | x(5), x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4), x(4), y(5) | x(7), x(5) | y(7), x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4) | x(7), x(5) | y(6), y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3), x(3), y(4) | x(6), x(4) | y(6), x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3) | x(5), x(3) | y(5), x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4), x(4), y(5), x(5), y(6) | x(7), x(6) | y(7), y(7), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5) | x(7), x(6) | y(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3), x(3), y(4), x(4), y(5) | x(6), x(5) | y(6), y(6), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3), x(4), y(4) | x(6), x(5) | y(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_T_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_64K_D_T @ RbPlus
    Pattern { swizzle: Swizzle(18), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3), x(3), y(4) | x(5), x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3), x(3), y(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2), x(3), y(3), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(0) | x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(0) | y(3) | x(4), x(4), y(4), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), z(0) | x(3) | y(3), x(3), y(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), z(0) | y(2) | x(3), x(3), y(3), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), z(0) | x(2) | y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(0) | x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(0) | y(3) | x(4), x(4), y(4), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), z(0) | x(3) | y(3), x(3), y(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), z(0) | y(2) | x(3), x(3), y(3), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), z(0) | x(2) | y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(6), x(4) | y(6), z(0) | x(5) | y(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), z(0) | y(4) | x(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(5), x(3) | y(5), z(0) | x(4) | y(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(5), x(3) | y(4), z(0) | y(3) | x(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(4), x(2) | y(4), z(0) | x(3) | y(3), x(3)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(1) | y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), z(1) | y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), z(1) | y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), z(1) | y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(5), z(1) | x(3) | y(4), z(0) | y(3) | x(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(4), z(1) | x(2) | y(4), z(0) | x(3) | y(3), x(3)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7), x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(6), x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(6), x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(5), x(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(2) | y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(2) | y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), z(2) | y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | z(2) | x(5), z(1) | x(3) | y(4), z(0) | y(3) | x(4), x(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | z(2) | x(4), z(1) | x(2) | y(4), z(0) | x(3) | y(3), x(3)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(6), z(2) | x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(5), x(2) | z(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7), x(4) | y(7), z(2) | y(5) | x(6), z(1) | x(5) | y(6)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), z(2) | y(4) | x(6), z(1) | x(5) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(6), x(3) | y(6), z(2) | y(4) | x(5), z(1) | x(4) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(6), x(3) | y(5), z(2) | y(3) | x(5), z(1) | x(4) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(5), x(2) | y(5), z(2) | y(3) | x(4), z(1) | x(3) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(3) | y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | z(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | z(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | z(3) | x(6), z(2) | x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | z(3) | x(5), x(2) | z(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7), z(3) | x(4) | y(7), z(2) | y(5) | x(6), z(1) | x(5) | y(6)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), z(3) | x(4) | y(6), z(2) | y(4) | x(6), z(1) | x(5) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(6), x(3) | z(3) | y(6), z(2) | y(4) | x(5), z(1) | x(4) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(6), x(3) | z(3) | y(5), z(2) | y(3) | x(5), z(1) | x(4) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(5), x(2) | z(3) | y(5), z(2) | y(3) | x(4), z(1) | x(3) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7), x(4) | y(7), z(3) | y(5) | x(6), z(2) | x(5) | y(6)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), z(3) | y(4) | x(6), z(2) | x(5) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(6), x(3) | y(6), z(3) | y(4) | x(5), z(2) | x(4) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(6), x(3) | y(5), y(3) | z(3) | x(5), z(2) | x(4) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(5), x(2) | y(5), y(3) | z(3) | x(4), z(2) | x(3) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(3) | y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | z(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | z(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | z(3) | x(6), z(2) | x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | z(3) | x(5), x(2) | z(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7), z(3) | x(4) | y(7), z(2) | y(5) | x(6), z(1) | x(5) | y(6)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), z(3) | x(4) | y(6), z(2) | y(4) | x(6), z(1) | x(5) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(6), x(3) | z(3) | y(6), z(2) | y(4) | x(5), z(1) | x(4) | y(5)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(6), x(3) | z(3) | y(5), z(2) | y(3) | x(5), z(1) | x(4) | y(4)]
    },
    // GFX10_SW_4K_S_X_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_4K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(5), x(2) | z(3) | y(5), z(2) | y(3) | x(4), z(1) | x(3) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3), x(3), y(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), z(0) | x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(0) | y(3) | x(4), x(4), y(4), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), z(0) | x(3) | y(3), x(3), y(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), z(0) | y(2) | x(3), x(3), y(3), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), z(0) | x(2) | y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), z(0) | x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(0) | y(3) | x(4), x(4), y(4), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), z(0) | x(3) | y(3), x(3), y(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), z(0) | y(2) | x(3), x(3), y(3), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), z(0) | x(2) | y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(6), x(4) | y(6), z(0) | x(5) | y(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), z(0) | y(4) | x(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(5), x(3) | y(5), z(0) | x(4) | y(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(5), x(3) | y(4), z(0) | y(3) | x(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(4), x(2) | y(4), z(0) | x(3) | y(3), x(3)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(1) | y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), z(1) | y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), z(1) | y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), z(1) | y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(5), z(1) | x(3) | y(4), z(0) | y(3) | x(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(4), z(1) | x(2) | y(4), z(0) | x(3) | y(3), x(3)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(7), x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(6), x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(6), x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(5), x(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), z(2) | y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(2) | y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), z(2) | y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | z(2) | x(5), z(1) | x(3) | y(4), z(0) | y(3) | x(4), x(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | z(2) | x(4), z(1) | x(2) | y(4), z(0) | x(3) | y(3), x(3)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(6), z(2) | x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(5), x(2) | z(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(7), x(4) | y(7), z(2) | y(5) | x(6), z(1) | x(5) | y(6)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), z(2) | y(4) | x(6), z(1) | x(5) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(6), x(3) | y(6), z(2) | y(4) | x(5), z(1) | x(4) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(6), x(3) | y(5), z(2) | y(3) | x(5), z(1) | x(4) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(5), x(2) | y(5), z(2) | y(3) | x(4), z(1) | x(3) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), z(3) | y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | z(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | z(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | z(3) | x(6), z(2) | x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | z(3) | x(5), x(2) | z(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(7), z(3) | x(4) | y(7), z(2) | y(5) | x(6), z(1) | x(5) | y(6)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), z(3) | x(4) | y(6), z(2) | y(4) | x(6), z(1) | x(5) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(6), x(3) | z(3) | y(6), z(2) | y(4) | x(5), z(1) | x(4) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(6), x(3) | z(3) | y(5), z(2) | y(3) | x(5), z(1) | x(4) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(5), x(2) | z(3) | y(5), z(2) | y(3) | x(4), z(1) | x(3) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(7), x(4) | y(7), z(3) | y(5) | x(6), z(2) | x(5) | y(6)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), z(3) | y(4) | x(6), z(2) | x(5) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(6), x(3) | y(6), z(3) | y(4) | x(5), z(2) | x(4) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(6), x(3) | y(5), y(3) | z(3) | x(5), z(2) | x(4) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(5), x(2) | y(5), y(3) | z(3) | x(4), z(2) | x(3) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), z(3) | y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | z(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | z(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | z(3) | x(6), z(2) | x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | z(3) | x(5), x(2) | z(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(7), z(3) | x(4) | y(7), z(2) | y(5) | x(6), z(1) | x(5) | y(6)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), z(3) | x(4) | y(6), z(2) | y(4) | x(6), z(1) | x(5) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(6), x(3) | z(3) | y(6), z(2) | y(4) | x(5), z(1) | x(4) | y(5)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(6), x(3) | z(3) | y(5), z(2) | y(3) | x(5), z(1) | x(4) | y(4)]
    },
    // GFX10_SW_4K_D_X_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_4K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(22), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(5), x(2) | z(3) | y(5), z(2) | y(3) | x(4), z(1) | x(3) | y(4)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), x(4), y(4), x(5) | y(10), y(5) | x(10), x(6) | y(9), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), x(4), y(4) | x(10), x(5) | y(9), y(5) | x(9), x(6) | y(8), y(6) | x(8), x(7) | y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), x(4) | y(9), y(4) | x(9), x(5) | y(8), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3) | x(9), x(4) | y(8), y(4) | x(8), x(5) | y(7), y(5) | x(7), x(6) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(2), x(3) | y(8), y(3) | x(8), x(4) | y(7), y(4) | x(7), x(5) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), z(0) | x(4) | y(4), y(4), x(5), y(5) | x(10), x(6) | y(9), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), z(0) | x(4) | y(4), y(3), y(4), x(5) | y(9), x(6) | y(8), y(5) | x(9), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), z(0) | x(4) | y(4), x(3), y(3), y(4) | x(9), x(5) | y(8), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), z(0) | x(4) | y(4), y(2), x(3), y(3) | x(9), x(5) | y(7), y(4) | x(8), x(6) | y(6), y(5) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), z(0) | x(4) | y(4), x(2), y(2), y(3) | x(8), x(3) | y(7), y(4) | x(7), x(5) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), z(0) | x(4) | y(4), y(4), x(5), y(5) | x(10), x(6) | y(9), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), z(0) | x(4) | y(4), y(3), y(4), x(5) | y(9), x(6) | y(8), y(5) | x(9), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), z(0) | x(4) | y(4), x(3), y(3), y(4) | x(9), x(5) | y(8), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), z(0) | x(4) | y(4), y(2), x(3), y(3) | x(9), x(5) | y(7), y(4) | x(8), x(6) | y(6), y(5) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), z(0) | x(4) | y(4), x(2), y(2), y(3) | x(8), x(3) | y(7), y(4) | x(7), x(5) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5), y(5), x(6) | y(9), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), y(3), x(5), x(6) | y(8), y(5) | x(9), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(3), y(3), x(5) | y(8), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(5) | y(5), z(0) | x(4) | y(4), y(2), x(3), y(3) | x(8), x(5) | y(7), x(6) | y(6), y(5) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(2), y(2), y(3) | x(7), x(3) | y(7), x(5) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5), y(5), x(6) | y(9), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), y(3), x(5), x(6) | y(8), y(5) | x(9), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(3), y(3), x(5) | y(8), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(5) | y(5), z(0) | x(4) | y(4), y(2), x(3), y(3) | x(8), x(5) | y(7), x(6) | y(6), y(5) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(2), y(2), y(3) | x(7), x(3) | y(7), x(5) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5) | y(5), y(5), x(6), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5) | y(5), y(3), y(5), x(6) | y(8), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5) | y(5), x(3), y(3), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5) | y(5), y(2), x(3), y(3) | x(8), x(6) | y(6), y(5) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5) | y(5), x(2), y(2), y(3) | x(7), x(3) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), x(5), x(6), y(6) | x(9), x(7) | y(8), y(7) | x(8), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), y(3), x(5), x(6) | y(8), y(6) | x(8), x(7) | y(7), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(6) | y(6), z(1) | x(4) | y(4), x(3), y(3), x(5) | y(8), x(6) | y(7), y(6) | x(7), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(6) | y(6), z(1) | x(4) | y(4), y(2), x(3), y(3) | x(7), x(5) | y(7), x(6) | y(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(6) | y(6), z(1) | x(4) | y(4), x(2), y(2), x(3) | y(7), y(3) | x(6), x(5) | y(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5), x(6), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), y(3), x(5), x(6) | y(8), y(6) | x(8), x(7) | y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(3), y(3), x(5) | y(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), y(2), x(3), y(3) | x(7), x(5) | y(7), x(6) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(2), y(2), x(3) | y(7), y(3) | x(6), x(5) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5) | y(6), x(6), y(6), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5) | y(6), y(3), x(6), y(6) | x(8), x(7) | y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5) | y(6), x(3), y(3), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5) | y(6), y(2), x(3), y(3) | x(7), x(6) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5) | y(6), x(2), y(2), x(3) | y(6), y(3) | x(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(7) | y(7), z(1) | x(4) | y(4), z(0) | y(5) | x(6), x(6), y(6), x(7) | y(8), y(7) | x(8), x(5) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(7) | y(7), z(1) | x(4) | y(4), z(0) | y(5) | x(6), y(3), x(6), x(7) | y(7), y(6) | x(8), x(5) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(7) | y(7), z(1) | x(4) | y(4), z(0) | y(5) | x(6), x(3), y(3), x(6) | y(7), y(6) | x(7), x(5) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), y(2), x(3), y(3) | x(7), x(6) | y(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), x(2), y(2), y(3) | x(6), x(3) | y(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(7) | y(7), z(1) | x(4) | y(4), z(0) | y(5) | x(6), x(5) | y(6), x(6), y(6), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(7) | y(7), z(1) | x(4) | y(4), z(0) | y(5) | x(6), x(5) | y(6), y(3), x(6), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(7) | y(7), z(1) | x(4) | y(4), z(0) | y(5) | x(6), x(5) | y(6), x(3), y(3), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(2), x(3), y(3) | x(7), x(6) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), x(2), y(2), y(3) | x(6), x(3) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(7) | y(7), z(1) | x(4) | y(4), z(0) | y(5) | x(6), x(5) | y(6), x(6) | y(6), y(6), x(7), y(7) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(7) | y(7), z(1) | x(4) | y(4), z(0) | y(5) | x(6), x(5) | y(6), x(6) | y(6), y(3), y(6), x(7) | y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(7) | y(7), z(1) | x(4) | y(4), z(0) | y(5) | x(6), x(5) | y(6), x(6) | y(6), x(3), y(3), y(6) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), x(6) | y(6), y(2), x(3), y(3) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), x(3) | y(6), x(2), y(2), y(3) | x(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(8) | y(8), z(1) | x(4) | y(4), z(0) | y(5) | x(7), x(5) | y(7), x(6), x(7), y(7) | x(8), x(6) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(8) | y(8), z(1) | x(4) | y(4), z(0) | y(5) | x(7), x(5) | y(7), y(3), x(6), x(7) | y(7), x(6) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(8) | y(8), z(1) | x(4) | y(4), z(0) | y(5) | x(7), x(5) | y(7), x(3), y(3), x(6) | y(7), x(6) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), y(2), x(3), y(3) | x(7), z(0) | x(6) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(8) | y(8), z(2) | x(4) | y(4), z(1) | y(5) | x(7), z(0) | x(5) | y(7), x(2), x(3), y(3) | x(6), y(2) | x(6) | y(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(8) | y(8), z(1) | x(4) | y(4), z(0) | y(5) | x(7), x(5) | y(7), x(6) | y(6), x(6), x(7), y(7) | x(8)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(8) | y(8), z(1) | x(4) | y(4), z(0) | y(5) | x(7), x(5) | y(7), x(6) | y(6), y(3), x(6), x(7) | y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(8) | y(8), z(1) | x(4) | y(4), z(0) | y(5) | x(7), x(5) | y(7), x(6) | y(6), x(3), y(3), x(6) | y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), y(2), x(3), y(3) | x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(8) | y(8), z(2) | x(4) | y(4), z(1) | y(5) | x(7), z(0) | x(5) | y(7), y(2) | x(6) | y(6), x(2), x(3), y(3) | x(6)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(8) | y(8), z(1) | x(4) | y(4), z(0) | y(5) | x(7), x(5) | y(7), x(6) | y(6), x(6) | y(8), x(7), y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(8) | y(8), z(1) | x(4) | y(4), z(0) | y(5) | x(7), x(5) | y(7), x(6) | y(6), x(6) | y(8), y(3), x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(8) | y(8), z(1) | x(4) | y(4), z(0) | y(5) | x(7), x(5) | y(7), x(6) | y(6), x(6) | y(8), x(3), y(3)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(3) | y(8), y(2), y(3)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(8) | y(8), z(2) | x(4) | y(4), z(1) | y(5) | x(7), z(0) | x(5) | y(7), y(2) | x(6) | y(6), x(3) | y(8), x(2), y(3)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(9) | y(9), z(1) | x(4) | y(4), z(0) | y(5) | x(8), x(5) | y(8), y(6) | x(7), x(7), y(7), x(6) | y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(9) | y(9), z(1) | x(4) | y(4), z(0) | y(5) | x(8), x(5) | y(8), y(6) | x(7), y(3), x(7), x(6) | y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(9) | y(9), z(1) | x(4) | y(4), z(0) | y(5) | x(8), x(5) | y(8), y(6) | x(7), x(3), y(3), x(6) | y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(9) | y(9), z(3) | x(4) | y(4), z(2) | y(5) | x(8), z(1) | x(5) | y(8), y(2) | y(6) | x(7), x(3), y(3), z(0) | x(6) | y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(9) | y(9), z(2) | x(4) | y(4), z(1) | y(5) | x(8), z(0) | x(5) | y(8), y(2) | y(6) | x(7), x(3), y(3), x(2) | x(6) | y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), y(4) | x(9) | y(9), z(1) | x(4) | y(4), z(0) | y(5) | x(8), x(5) | y(8), y(6) | x(7), x(6) | y(7), x(7), y(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(4) | x(9) | y(9), z(1) | x(4) | y(4), z(0) | y(5) | x(8), x(5) | y(8), y(6) | x(7), x(6) | y(7), y(3), x(7)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(4) | x(9) | y(9), z(1) | x(4) | y(4), z(0) | y(5) | x(8), x(5) | y(8), y(6) | x(7), x(6) | y(7), x(3), y(3)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(4) | x(9) | y(9), z(3) | x(4) | y(4), z(2) | y(5) | x(8), z(1) | x(5) | y(8), y(2) | y(6) | x(7), z(0) | x(6) | y(7), x(3), y(3)]
    },
    // GFX10_SW_64K_Z_X_1xaa_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_64K_Z_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(24), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(9) | y(9), z(2) | x(4) | y(4), z(1) | y(5) | x(8), z(0) | x(5) | y(8), y(2) | y(6) | x(7), x(2) | x(6) | y(7), x(3), y(3)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(0) | x(4) | y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(0) | y(3) | x(4), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), z(0) | x(3) | y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), z(0) | y(2) | x(3), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), z(0) | x(2) | y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(0) | x(4) | y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(0) | y(3) | x(4), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), z(0) | x(3) | y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), z(0) | y(2) | x(3), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), z(0) | x(2) | y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(6), x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(5), x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(5), x(3) | y(4), z(0) | y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(4), x(2) | y(4), z(0) | x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(1) | y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), z(1) | y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), z(1) | y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), z(1) | y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(5), z(1) | x(3) | y(4), z(0) | y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(4), z(1) | x(2) | y(4), z(0) | x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7), x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(6), x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(6), x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(5), x(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(2) | y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(2) | y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), z(2) | y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | z(2) | x(5), z(1) | x(3) | y(4), z(0) | y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | z(2) | x(4), z(1) | x(2) | y(4), z(0) | x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(6), z(2) | x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(5), x(2) | z(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(8), x(4) | y(8), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(8), x(4) | y(7), z(2) | y(4) | x(7), z(1) | x(5) | y(6), z(0) | y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(7), x(3) | y(7), z(2) | y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(7), x(3) | y(6), z(2) | y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(6), x(2) | y(6), z(2) | y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(3) | y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | z(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | z(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | z(3) | x(6), z(2) | x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | z(3) | x(5), x(2) | z(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(8), z(3) | x(4) | y(8), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(8), z(3) | x(4) | y(7), z(2) | y(4) | x(7), z(1) | x(5) | y(6), z(0) | y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(7), x(3) | z(3) | y(7), z(2) | y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(7), x(3) | z(3) | y(6), z(2) | y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(6), x(2) | z(3) | y(6), z(2) | y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(9), x(4) | y(9), z(3) | y(5) | x(8), z(2) | x(5) | y(8), z(1) | y(6) | x(7), z(0) | x(6) | y(7), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(9), x(4) | y(8), z(3) | y(4) | x(8), z(2) | x(5) | y(7), z(1) | y(5) | x(7), z(0) | x(6) | y(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(8), x(3) | y(8), z(3) | y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(8), x(3) | y(7), y(3) | z(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(7), x(2) | y(7), y(3) | z(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | z(4) | x(8), z(3) | x(4) | y(8), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | z(4) | x(8), z(3) | x(4) | y(7), z(2) | y(4) | x(7), z(1) | x(5) | y(6), z(0) | y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | z(4) | x(7), x(3) | z(3) | y(7), z(2) | y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | z(4) | x(7), x(3) | z(3) | y(6), z(2) | y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | z(4) | x(6), x(2) | z(3) | y(6), z(2) | y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(9), x(4) | z(4) | y(9), z(3) | y(5) | x(8), z(2) | x(5) | y(8), z(1) | y(6) | x(7), z(0) | x(6) | y(7), y(7), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(9), x(4) | z(4) | y(8), z(3) | y(4) | x(8), z(2) | x(5) | y(7), z(1) | y(5) | x(7), z(0) | x(6) | y(6), y(6), x(7)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), y(2), x(2), y(3) | x(8), x(3) | z(4) | y(8), z(3) | y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(6), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), y(1), x(1), x(2), y(2) | x(8), x(3) | z(4) | y(7), y(3) | z(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5), y(5), x(6)]
    },
    // GFX10_SW_64K_S_X_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_64K_S_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, y(0), y(1), x(0), x(1), y(2) | x(7), x(2) | z(4) | y(7), y(3) | z(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), z(0) | x(4) | y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(0) | y(3) | x(4), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), z(0) | x(3) | y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), z(0) | y(2) | x(3), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), z(0) | x(2) | y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), z(0) | x(4) | y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(0) | y(3) | x(4), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), z(0) | x(3) | y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), z(0) | y(2) | x(3), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), z(0) | x(2) | y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(6), x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(5), x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(5), x(3) | y(4), z(0) | y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(4), x(2) | y(4), z(0) | x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(1) | y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), z(1) | y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), z(1) | y(2) | x(4), z(0) | x(3) | y(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), z(1) | y(2) | x(3), z(0) | x(2) | y(3), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(5), z(1) | x(3) | y(4), z(0) | y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(4), z(1) | x(2) | y(4), z(0) | x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(7), x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(6), x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(6), x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(5), x(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), z(2) | y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(2) | y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), z(2) | y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | z(2) | x(5), z(1) | x(3) | y(4), z(0) | y(3) | x(4), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | z(2) | x(4), z(1) | x(2) | y(4), z(0) | x(3) | y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(6), z(2) | x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(5), x(2) | z(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(8), x(4) | y(8), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(8), x(4) | y(7), z(2) | y(4) | x(7), z(1) | x(5) | y(6), z(0) | y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(7), x(3) | y(7), z(2) | y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(7), x(3) | y(6), z(2) | y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(6), x(2) | y(6), z(2) | y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), z(3) | y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | z(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5), y(5), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | z(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | z(3) | x(6), z(2) | x(3) | y(5), z(1) | y(3) | x(5), z(0) | x(4) | y(4), y(4), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | z(3) | x(5), x(2) | z(2) | y(5), z(1) | y(3) | x(4), z(0) | x(3) | y(4), y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(8), z(3) | x(4) | y(8), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(8), z(3) | x(4) | y(7), z(2) | y(4) | x(7), z(1) | x(5) | y(6), z(0) | y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(7), x(3) | z(3) | y(7), z(2) | y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(7), x(3) | z(3) | y(6), z(2) | y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(6), x(2) | z(3) | y(6), z(2) | y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(9), x(4) | y(9), z(3) | y(5) | x(8), z(2) | x(5) | y(8), z(1) | y(6) | x(7), z(0) | x(6) | y(7), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(9), x(4) | y(8), z(3) | y(4) | x(8), z(2) | x(5) | y(7), z(1) | y(5) | x(7), z(0) | x(6) | y(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(8), x(3) | y(8), z(3) | y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(8), x(3) | y(7), y(3) | z(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(7), x(2) | y(7), y(3) | z(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | z(4) | x(8), z(3) | x(4) | y(8), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(6), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | z(4) | x(8), z(3) | x(4) | y(7), z(2) | y(4) | x(7), z(1) | x(5) | y(6), z(0) | y(5) | x(6), x(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | z(4) | x(7), x(3) | z(3) | y(7), z(2) | y(4) | x(6), z(1) | x(4) | y(6), z(0) | x(5) | y(5), x(5), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | z(4) | x(7), x(3) | z(3) | y(6), z(2) | y(3) | x(6), z(1) | x(4) | y(5), z(0) | y(4) | x(5), x(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | z(4) | x(6), x(2) | z(3) | y(6), z(2) | y(3) | x(5), z(1) | x(3) | y(5), z(0) | x(4) | y(4), x(4), y(5), x(5)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), y(1), y(0), y(2), x(3), y(3), y(4) | x(9), x(4) | z(4) | y(9), z(3) | y(5) | x(8), z(2) | x(5) | y(8), z(1) | y(6) | x(7), z(0) | x(6) | y(7), y(7), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3) | x(9), x(4) | z(4) | y(8), z(3) | y(4) | x(8), z(2) | x(5) | y(7), z(1) | y(5) | x(7), z(0) | x(6) | y(6), y(6), x(7)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(3) | x(8), x(3) | z(4) | y(8), z(3) | y(4) | x(7), z(2) | x(4) | y(7), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(6), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2) | x(8), x(3) | z(4) | y(7), y(3) | z(3) | x(7), z(2) | x(4) | y(6), z(1) | y(4) | x(6), z(0) | x(5) | y(5), y(5), x(6)]
    },
    // GFX10_SW_64K_D_X_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_64K_D_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2) | x(7), x(2) | z(4) | y(7), y(3) | z(3) | x(6), z(2) | x(3) | y(6), z(1) | y(4) | x(5), z(0) | x(4) | y(5), y(5), x(5)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), x(4), y(4), x(5) | y(10), y(5) | x(10), x(6) | y(9), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(3), x(4), y(4) | x(10), x(5) | y(9), y(5) | x(9), x(6) | y(8), y(6) | x(8), x(7) | y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), x(3), y(3), x(4) | y(9), y(4) | x(9), x(5) | y(8), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3) | x(9), x(4) | y(8), y(4) | x(8), x(5) | y(7), y(5) | x(7), x(6) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), x(2), y(2), x(3) | y(8), y(3) | x(8), x(4) | y(7), y(4) | x(7), x(5) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(0) | x(4) | y(4), y(4), x(5), y(5) | x(10), x(6) | y(9), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(0) | x(4) | y(4), y(3), y(4), x(5) | y(9), x(6) | y(8), y(5) | x(9), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), z(0) | x(4) | y(4), x(3), y(3), y(4) | x(9), x(5) | y(8), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), z(0) | x(4) | y(4), y(2), x(3), y(3) | x(9), x(5) | y(7), y(4) | x(8), x(6) | y(6), y(5) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), z(0) | x(4) | y(4), x(2), y(2), y(3) | x(8), x(3) | y(7), y(4) | x(7), x(5) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), z(0) | x(4) | y(4), y(4), x(5), y(5) | x(10), x(6) | y(9), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), z(0) | x(4) | y(4), y(3), y(4), x(5) | y(9), x(6) | y(8), y(5) | x(9), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), z(0) | x(4) | y(4), x(3), y(3), y(4) | x(9), x(5) | y(8), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), z(0) | x(4) | y(4), y(2), x(3), y(3) | x(9), x(5) | y(7), y(4) | x(8), x(6) | y(6), y(5) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), z(0) | x(4) | y(4), x(2), y(2), y(3) | x(8), x(3) | y(7), y(4) | x(7), x(5) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5), y(5), x(6) | y(9), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), y(3), x(5), x(6) | y(8), y(5) | x(9), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(3), y(3), x(5) | y(8), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(5) | y(5), z(0) | x(4) | y(4), y(2), x(3), y(3) | x(8), x(5) | y(7), x(6) | y(6), y(5) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(2), y(2), y(3) | x(7), x(3) | y(7), x(5) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5), y(5), x(6) | y(9), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), y(3), x(5), x(6) | y(8), y(5) | x(9), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(3), y(3), x(5) | y(8), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(5) | y(5), z(0) | x(4) | y(4), y(2), x(3), y(3) | x(8), x(5) | y(7), x(6) | y(6), y(5) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(2), y(2), y(3) | x(7), x(3) | y(7), x(5) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5) | x(6) | y(6), y(5), x(6), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5) | x(6) | y(6), y(3), y(5), x(6) | y(8), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5) | x(6) | y(6), x(3), y(3), y(5) | x(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5) | x(6) | y(6), y(2), x(3), y(3) | x(8), x(6) | y(6), y(5) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(5) | y(5), z(0) | x(4) | y(4), x(5) | x(6) | y(6), x(2), y(2), y(3) | x(7), x(3) | y(6), y(5) | x(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), x(5), x(6), y(6) | x(9), x(7) | y(8), y(7) | x(8), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), y(3), x(5), x(6) | y(8), y(6) | x(8), x(7) | y(7), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(6) | y(6), z(1) | x(4) | y(4), x(3), y(3), x(5) | y(8), x(6) | y(7), y(6) | x(7), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(6) | y(6), z(1) | x(4) | y(4), y(2), x(3), y(3) | x(7), x(5) | y(7), x(6) | y(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(6) | y(6), z(1) | x(4) | y(4), x(2), y(2), x(3) | y(7), y(3) | x(6), x(5) | y(6), z(0) | x(5) | y(5)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5), x(6), y(6) | x(9), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), y(3), x(5), x(6) | y(8), y(6) | x(8), x(7) | y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(3), y(3), x(5) | y(8), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), y(2), x(3), y(3) | x(7), x(5) | y(7), x(6) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(2), y(2), x(3) | y(7), y(3) | x(6), x(5) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5) | x(7) | y(7), x(6), y(6), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5) | x(7) | y(7), y(3), x(6), y(6) | x(8), x(7) | y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5) | x(7) | y(7), x(3), y(3), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5) | x(7) | y(7), y(2), x(3), y(3) | x(7), x(6) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(6) | y(6), z(1) | x(4) | y(4), z(0) | x(5) | y(5), x(5) | x(7) | y(7), x(2), y(2), x(3) | y(6), y(3) | x(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), x(6), y(6), x(7) | y(8), y(7) | x(8), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), y(3), x(6), x(7) | y(7), y(6) | x(8), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), x(3), y(3), x(6) | y(7), y(6) | x(7), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), y(2), x(3), y(3) | x(7), x(6) | y(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), x(2), y(2), y(3) | x(6), x(3) | y(6), z(0) | x(5) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), x(6), y(6), x(7) | y(8), y(7) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(3), x(6), x(7) | y(7), y(6) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), x(3), y(3), x(6) | y(7), y(6) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), y(2), x(3), y(3) | x(7), x(6) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), x(2), y(2), y(3) | x(6), x(3) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), x(6) | x(8) | y(8), y(6), x(7), y(7) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), x(6) | x(8) | y(8), y(3), y(6), x(7) | y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), x(6) | x(8) | y(8), x(3), y(3), y(6) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), x(6) | x(8) | y(8), y(2), x(3), y(3) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(7) | y(7), z(2) | x(4) | y(4), z(1) | y(5) | x(6), z(0) | x(5) | y(6), x(3) | x(8) | y(8), x(2), y(2), y(3) | x(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), x(6), x(7), y(7) | x(8), z(0) | x(6) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), y(3), x(6), x(7) | y(7), z(0) | x(6) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), x(3), y(3), x(6) | y(7), z(0) | x(6) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), y(2), x(3), y(3) | x(7), z(0) | x(6) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(8) | y(8), z(2) | x(4) | y(4), z(1) | y(5) | x(7), z(0) | x(5) | y(7), x(2), x(3), y(3) | x(6), y(2) | x(6) | y(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(6), x(7), y(7) | x(8)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), y(3), x(6), x(7) | y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(3), y(3), x(6) | y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), y(2), x(3), y(3) | x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(8) | y(8), z(2) | x(4) | y(4), z(1) | y(5) | x(7), z(0) | x(5) | y(7), y(2) | x(6) | y(6), x(2), x(3), y(3) | x(6)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(6) | x(9) | y(9), x(7), y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(6) | x(9) | y(9), y(3), x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(6) | x(9) | y(9), x(3), y(3)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(8) | y(8), z(3) | x(4) | y(4), z(2) | y(5) | x(7), z(1) | x(5) | y(7), z(0) | x(6) | y(6), x(3) | x(9) | y(9), y(2), y(3)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(8) | y(8), z(2) | x(4) | y(4), z(1) | y(5) | x(7), z(0) | x(5) | y(7), y(2) | x(6) | y(6), x(3) | x(9) | y(9), x(2), y(3)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(9) | y(9), x(4) | y(4) | z(4), z(3) | y(5) | x(8), z(2) | x(5) | y(8), z(1) | y(6) | x(7), x(7), y(7), z(0) | x(6) | y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(9) | y(9), x(4) | y(4) | z(4), z(3) | y(5) | x(8), z(2) | x(5) | y(8), z(1) | y(6) | x(7), y(3), x(7), z(0) | x(6) | y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(9) | y(9), x(4) | y(4) | z(4), z(3) | y(5) | x(8), z(2) | x(5) | y(8), z(1) | y(6) | x(7), x(3), y(3), z(0) | x(6) | y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(9) | y(9), z(3) | x(4) | y(4), z(2) | y(5) | x(8), z(1) | x(5) | y(8), y(2) | y(6) | x(7), x(3), y(3), z(0) | x(6) | y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(9) | y(9), z(2) | x(4) | y(4), z(1) | y(5) | x(8), z(0) | x(5) | y(8), y(2) | y(6) | x(7), x(3), y(3), x(2) | x(6) | y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), x(2), x(3), y(0), y(1), y(2), y(3), y(4) | x(9) | y(9), x(4) | y(4) | z(4), z(3) | y(5) | x(8), z(2) | x(5) | y(8), z(1) | y(6) | x(7), z(0) | x(6) | y(7), x(7), y(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), x(1), x(2), y(0), y(1), y(2), x(3), y(4) | x(9) | y(9), x(4) | y(4) | z(4), z(3) | y(5) | x(8), z(2) | x(5) | y(8), z(1) | y(6) | x(7), z(0) | x(6) | y(7), y(3), x(7)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), x(1), y(0), y(1), x(2), y(2), y(4) | x(9) | y(9), x(4) | y(4) | z(4), z(3) | y(5) | x(8), z(2) | x(5) | y(8), z(1) | y(6) | x(7), z(0) | x(6) | y(7), x(3), y(3)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(4) | x(9) | y(9), z(3) | x(4) | y(4), z(2) | y(5) | x(8), z(1) | x(5) | y(8), y(2) | y(6) | x(7), z(0) | x(6) | y(7), x(3), y(3)]
    },
    // GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_64K_R_X 1xaa @ RbPlus
    Pattern { swizzle: Swizzle(27), thick: false, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(4) | x(9) | y(9), z(2) | x(4) | y(4), z(1) | y(5) | x(8), z(0) | x(5) | y(8), y(2) | y(6) | x(7), x(2) | x(6) | y(7), x(3), y(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(3) | z(3), x(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), x(2) | y(2) | z(3), x(2), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), x(2) | y(2) | z(2), x(2), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(2) | z(2), x(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), x(1) | y(1) | z(2), x(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(3) | z(3), x(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), x(2) | y(2) | z(3), x(2), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), x(2) | y(2) | z(2), x(2), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(2) | z(2), x(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), x(1) | y(1) | z(2), x(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(3) | z(3), x(2) | z(2) | y(3), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(3) | z(3), x(2) | y(2) | z(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(2) | z(3), x(1) | y(2) | z(2), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(3) | z(3), x(2) | z(2) | y(3), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(3) | z(3), x(2) | y(2) | z(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(2) | z(3), x(1) | y(2) | z(2), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(5), x(3) | y(4) | z(4), y(3) | z(3) | x(4), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(4), x(2) | y(4) | z(4), x(3) | y(3) | z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(4), x(2) | z(3) | y(4), z(2) | x(3) | y(3), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(4), x(2) | y(3) | z(3), y(2) | z(2) | x(3), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(3), x(1) | y(3) | z(3), x(2) | y(2) | z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(3) | z(3), x(2) | z(2) | y(3), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(3) | z(3), x(2) | y(2) | z(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(2) | z(3), x(1) | y(2) | z(2), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(5), x(3) | y(4) | z(4), y(3) | z(3) | x(4), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(4), x(2) | y(4) | z(4), x(3) | y(3) | z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(4), x(2) | z(3) | y(4), z(2) | x(3) | y(3), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(4), x(2) | y(3) | z(3), y(2) | z(2) | x(3), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(3), x(1) | y(3) | z(3), x(2) | y(2) | z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3) | y(4) | x(5), y(3) | x(4) | z(4), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3) | x(4) | y(4), x(3) | y(3) | z(4), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2) | x(4) | y(4), x(3) | y(3) | z(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2) | y(3) | x(4), y(2) | x(3) | z(3), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2) | x(3) | y(3), x(2) | y(2) | z(3), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(5), x(3) | y(4) | z(4), y(3) | z(3) | x(4), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(4), x(2) | y(4) | z(4), x(3) | y(3) | z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(4), x(2) | z(3) | y(4), z(2) | x(3) | y(3), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(4), x(2) | y(3) | z(3), y(2) | z(2) | x(3), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(3), x(1) | y(3) | z(3), x(2) | y(2) | z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3) | y(4) | x(5), y(3) | x(4) | z(4), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3) | x(4) | y(4), x(3) | y(3) | z(4), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2) | x(4) | y(4), x(3) | y(3) | z(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2) | y(3) | x(4), y(2) | x(3) | z(3), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2) | x(3) | y(3), x(2) | y(2) | z(3), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3) | x(5), x(4) | y(4) | z(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3) | x(4), x(3) | y(4) | z(4), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2), y(3) | x(4), x(3) | z(3) | y(4), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2), y(2) | x(4), x(3) | y(3) | z(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2), y(2) | x(3), x(2) | y(3) | z(3), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3) | y(4) | x(5), y(3) | x(4) | z(4), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3) | x(4) | y(4), x(3) | y(3) | z(4), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2) | x(4) | y(4), x(3) | y(3) | z(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2) | y(3) | x(4), y(2) | x(3) | z(3), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2) | x(3) | y(3), x(2) | y(2) | z(3), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3) | x(5), x(4) | y(4) | z(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3) | x(4), x(3) | y(4) | z(4), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2), y(3) | x(4), x(3) | z(3) | y(4), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2), y(2) | x(4), x(3) | y(3) | z(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2), y(2) | x(3), x(2) | y(3) | z(3), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4), y(4) | z(4) | x(5), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3), x(3), x(4) | y(4) | z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2), y(3), x(3), z(3) | x(4) | y(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2), y(2), x(3), y(3) | z(3) | x(4), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2), y(2), x(2), x(3) | y(3) | z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3) | x(5), x(4) | y(4) | z(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3) | x(4), x(3) | y(4) | z(4), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2), y(3) | x(4), x(3) | z(3) | y(4), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2), y(2) | x(4), x(3) | y(3) | z(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2), y(2) | x(3), x(2) | y(3) | z(3), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4), y(4) | z(4) | x(5), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3), x(3), x(4) | y(4) | z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2), y(3), x(3), z(3) | x(4) | y(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2), y(2), x(3), y(3) | z(3) | x(4), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_T_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_64K_S3_T @ RbPlus
    Pattern { swizzle: Swizzle(17), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2), y(2), x(2), x(3) | y(3) | z(3), y(3), x(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(3) | z(3), x(3), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), x(2) | y(2) | z(3), x(2), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), x(2) | y(2) | z(2), x(2), z(2), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(2) | z(2), x(2), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), x(1) | y(1) | z(2), x(1), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(3) | z(3), x(3), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), x(2) | y(2) | z(3), x(2), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), x(2) | y(2) | z(2), x(2), z(2), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(2) | z(2), x(2), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), x(1) | y(1) | z(2), x(1), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(3) | z(3), x(2) | z(2) | y(3), z(2), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(3) | z(3), x(2) | y(2) | z(2), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(2) | z(3), x(1) | y(2) | z(2), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(3) | z(3), x(2) | z(2) | y(3), z(2), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(3) | z(3), x(2) | y(2) | z(2), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(2) | z(3), x(1) | y(2) | z(2), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(5) | z(5), x(3) | y(4) | z(4), y(3) | z(3) | x(4), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(4) | z(5), x(2) | y(4) | z(4), x(3) | y(3) | z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(4) | z(4), x(2) | z(3) | y(4), z(2) | x(3) | y(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(4) | z(4), x(2) | y(3) | z(3), y(2) | z(2) | x(3), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(3) | z(4), x(1) | y(3) | z(3), x(2) | y(2) | z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(3) | z(3), x(2) | z(2) | y(3), z(2), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(3) | z(3), x(2) | y(2) | z(2), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(2) | z(3), x(1) | y(2) | z(2), z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(5) | z(5), x(3) | y(4) | z(4), y(3) | z(3) | x(4), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(4) | z(5), x(2) | y(4) | z(4), x(3) | y(3) | z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(4) | z(4), x(2) | z(3) | y(4), z(2) | x(3) | y(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(4) | z(4), x(2) | y(3) | z(3), y(2) | z(2) | x(3), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(3) | z(4), x(1) | y(3) | z(3), x(2) | y(2) | z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(6) | z(6), x(3) | y(5) | z(5), z(3) | y(4) | x(5), y(3) | x(4) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(5) | z(6), x(2) | y(5) | z(5), z(3) | x(4) | y(4), x(3) | y(3) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(5) | z(5), x(2) | z(4) | y(5), z(2) | x(4) | y(4), x(3) | y(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(5) | z(5), x(2) | y(4) | z(4), z(2) | y(3) | x(4), y(2) | x(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(4) | z(5), x(1) | y(4) | z(4), z(2) | x(3) | y(3), x(2) | y(2) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(5) | z(5), x(3) | y(4) | z(4), y(3) | z(3) | x(4), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(4) | z(5), x(2) | y(4) | z(4), x(3) | y(3) | z(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(4) | z(4), x(2) | z(3) | y(4), z(2) | x(3) | y(3), y(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(4) | z(4), x(2) | y(3) | z(3), y(2) | z(2) | x(3), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(3) | z(4), x(1) | y(3) | z(3), x(2) | y(2) | z(2), y(2)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(6) | z(6), x(3) | y(5) | z(5), z(3) | y(4) | x(5), y(3) | x(4) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(5) | z(6), x(2) | y(5) | z(5), z(3) | x(4) | y(4), x(3) | y(3) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(5) | z(5), x(2) | z(4) | y(5), z(2) | x(4) | y(4), x(3) | y(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(5) | z(5), x(2) | y(4) | z(4), z(2) | y(3) | x(4), y(2) | x(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(4) | z(5), x(1) | y(4) | z(4), z(2) | x(3) | y(3), x(2) | y(2) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(6) | z(6), x(3) | y(5) | z(5), z(3) | y(4) | x(5), y(3) | x(4) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(5) | z(6), x(2) | y(5) | z(5), z(3) | x(4) | y(4), x(3) | y(3) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(5) | z(5), x(2) | z(4) | y(5), z(2) | x(4) | y(4), x(3) | y(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(5) | z(5), x(2) | y(4) | z(4), z(2) | y(3) | x(4), y(2) | x(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(4) | z(5), x(1) | y(4) | z(4), z(2) | x(3) | y(3), x(2) | y(2) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(6) | z(6), x(3) | y(5) | z(5), z(3) | y(4) | x(5), y(3) | x(4) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(5) | z(6), x(2) | y(5) | z(5), z(3) | x(4) | y(4), x(3) | y(3) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(5) | z(5), x(2) | z(4) | y(5), z(2) | x(4) | y(4), x(3) | y(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(5) | z(5), x(2) | y(4) | z(4), z(2) | y(3) | x(4), y(2) | x(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(4) | z(5), x(1) | y(4) | z(4), z(2) | x(3) | y(3), x(2) | y(2) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(6) | z(6), x(3) | y(5) | z(5), z(3) | y(4) | x(5), y(3) | x(4) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(5) | z(6), x(2) | y(5) | z(5), z(3) | x(4) | y(4), x(3) | y(3) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(5) | z(5), x(2) | z(4) | y(5), z(2) | x(4) | y(4), x(3) | y(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(5) | z(5), x(2) | y(4) | z(4), z(2) | y(3) | x(4), y(2) | x(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(4) | z(5), x(1) | y(4) | z(4), z(2) | x(3) | y(3), x(2) | y(2) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(6) | z(6), x(3) | y(5) | z(5), z(3) | y(4) | x(5), y(3) | x(4) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(5) | z(6), x(2) | y(5) | z(5), z(3) | x(4) | y(4), x(3) | y(3) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(5) | z(5), x(2) | z(4) | y(5), z(2) | x(4) | y(4), x(3) | y(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(5) | z(5), x(2) | y(4) | z(4), z(2) | y(3) | x(4), y(2) | x(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(4) | z(5), x(1) | y(4) | z(4), z(2) | x(3) | y(3), x(2) | y(2) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(6) | z(6), x(3) | y(5) | z(5), z(3) | y(4) | x(5), y(3) | x(4) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(5) | z(6), x(2) | y(5) | z(5), z(3) | x(4) | y(4), x(3) | y(3) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(5) | z(5), x(2) | z(4) | y(5), z(2) | x(4) | y(4), x(3) | y(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(5) | z(5), x(2) | y(4) | z(4), z(2) | y(3) | x(4), y(2) | x(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(4) | z(5), x(1) | y(4) | z(4), z(2) | x(3) | y(3), x(2) | y(2) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(6) | z(6), x(3) | y(5) | z(5), z(3) | y(4) | x(5), y(3) | x(4) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(5) | z(6), x(2) | y(5) | z(5), z(3) | x(4) | y(4), x(3) | y(3) | z(4)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(5) | z(5), x(2) | z(4) | y(5), z(2) | x(4) | y(4), x(3) | y(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(5) | z(5), x(2) | y(4) | z(4), z(2) | y(3) | x(4), y(2) | x(3) | z(3)]
    },
    // GFX10_SW_4K_S3_X_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_4K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(21), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(4) | z(5), x(1) | y(4) | z(4), z(2) | x(3) | y(3), x(2) | y(2) | z(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2), x(2), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(3) | z(3), x(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), x(2) | y(2) | z(3), x(2), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), x(2) | y(2) | z(2), x(2), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(2) | z(2), x(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), x(1) | y(1) | z(2), x(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(3) | z(3), x(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), x(2) | y(2) | z(3), x(2), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), x(2) | y(2) | z(2), x(2), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(2) | z(2), x(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), x(1) | y(1) | z(2), x(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(3) | z(3), x(2) | z(2) | y(3), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(3) | z(3), x(2) | y(2) | z(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(2) | z(3), x(1) | y(2) | z(2), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(3) | z(3), x(2) | z(2) | y(3), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(3) | z(3), x(2) | y(2) | z(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(2) | z(3), x(1) | y(2) | z(2), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(5) | z(5), x(3) | y(4) | z(4), y(3) | z(3) | x(4), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(4) | z(5), x(2) | y(4) | z(4), x(3) | y(3) | z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(4) | z(4), x(2) | z(3) | y(4), z(2) | x(3) | y(3), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(4) | z(4), x(2) | y(3) | z(3), y(2) | z(2) | x(3), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(3) | z(4), x(1) | y(3) | z(3), x(2) | y(2) | z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(3) | z(3), x(2) | z(2) | y(3), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(3) | z(3), x(2) | y(2) | z(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(2) | z(3), x(1) | y(2) | z(2), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(5) | z(5), x(3) | y(4) | z(4), y(3) | z(3) | x(4), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(4) | z(5), x(2) | y(4) | z(4), x(3) | y(3) | z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(4) | z(4), x(2) | z(3) | y(4), z(2) | x(3) | y(3), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(4) | z(4), x(2) | y(3) | z(3), y(2) | z(2) | x(3), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(3) | z(4), x(1) | y(3) | z(3), x(2) | y(2) | z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(6) | z(6), x(3) | y(5) | z(5), z(3) | y(4) | x(5), y(3) | x(4) | z(4), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(5) | z(6), x(2) | y(5) | z(5), z(3) | x(4) | y(4), x(3) | y(3) | z(4), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(5) | z(5), x(2) | z(4) | y(5), z(2) | x(4) | y(4), x(3) | y(3) | z(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(5) | z(5), x(2) | y(4) | z(4), z(2) | y(3) | x(4), y(2) | x(3) | z(3), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(4) | z(5), x(1) | y(4) | z(4), z(2) | x(3) | y(3), x(2) | y(2) | z(3), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(5) | z(5), x(3) | y(4) | z(4), y(3) | z(3) | x(4), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(4) | z(5), x(2) | y(4) | z(4), x(3) | y(3) | z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(4) | z(4), x(2) | z(3) | y(4), z(2) | x(3) | y(3), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(4) | z(4), x(2) | y(3) | z(3), y(2) | z(2) | x(3), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(3) | z(4), x(1) | y(3) | z(3), x(2) | y(2) | z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(6) | z(6), x(3) | y(5) | z(5), z(3) | y(4) | x(5), y(3) | x(4) | z(4), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(5) | z(6), x(2) | y(5) | z(5), z(3) | x(4) | y(4), x(3) | y(3) | z(4), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(5) | z(5), x(2) | z(4) | y(5), z(2) | x(4) | y(4), x(3) | y(3) | z(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(5) | z(5), x(2) | y(4) | z(4), z(2) | y(3) | x(4), y(2) | x(3) | z(3), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(4) | z(5), x(1) | y(4) | z(4), z(2) | x(3) | y(3), x(2) | y(2) | z(3), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(7) | z(7), x(3) | y(6) | z(6), z(3) | y(5) | x(6), y(3) | x(5) | z(5), x(4) | y(4) | z(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(6) | z(7), x(2) | y(6) | z(6), z(3) | x(5) | y(5), y(3) | x(4) | z(5), x(3) | y(4) | z(4), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(6) | z(6), x(2) | z(5) | y(6), z(2) | x(5) | y(5), y(3) | x(4) | z(4), x(3) | z(3) | y(4), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(6) | z(6), x(2) | y(5) | z(5), z(2) | y(4) | x(5), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(5) | z(6), x(1) | y(5) | z(5), z(2) | x(4) | y(4), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(6) | z(6), x(3) | y(5) | z(5), z(3) | y(4) | x(5), y(3) | x(4) | z(4), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(5) | z(6), x(2) | y(5) | z(5), z(3) | x(4) | y(4), x(3) | y(3) | z(4), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(5) | z(5), x(2) | z(4) | y(5), z(2) | x(4) | y(4), x(3) | y(3) | z(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(5) | z(5), x(2) | y(4) | z(4), z(2) | y(3) | x(4), y(2) | x(3) | z(3), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(4) | z(5), x(1) | y(4) | z(4), z(2) | x(3) | y(3), x(2) | y(2) | z(3), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(7) | z(7), x(3) | y(6) | z(6), z(3) | y(5) | x(6), y(3) | x(5) | z(5), x(4) | y(4) | z(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(6) | z(7), x(2) | y(6) | z(6), z(3) | x(5) | y(5), y(3) | x(4) | z(5), x(3) | y(4) | z(4), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(6) | z(6), x(2) | z(5) | y(6), z(2) | x(5) | y(5), y(3) | x(4) | z(4), x(3) | z(3) | y(4), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(6) | z(6), x(2) | y(5) | z(5), z(2) | y(4) | x(5), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(5) | z(6), x(1) | y(5) | z(5), z(2) | x(4) | y(4), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(8) | z(8), x(3) | y(7) | z(7), z(3) | y(6) | x(7), y(3) | x(6) | z(6), x(4) | y(5) | z(5), y(4) | z(4) | x(5), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(7) | z(8), x(2) | y(7) | z(7), z(3) | x(6) | y(6), y(3) | x(5) | z(6), x(3) | y(5) | z(5), x(4) | y(4) | z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(7) | z(7), x(2) | z(6) | y(7), z(2) | x(6) | y(6), y(3) | x(5) | z(5), x(3) | z(4) | y(5), z(3) | x(4) | y(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(7) | z(7), x(2) | y(6) | z(6), z(2) | y(5) | x(6), y(2) | x(5) | z(5), x(3) | y(4) | z(4), y(3) | z(3) | x(4), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(6) | z(7), x(1) | y(6) | z(6), z(2) | x(5) | y(5), y(2) | x(4) | z(5), x(2) | y(4) | z(4), x(3) | y(3) | z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(7) | z(7), x(3) | y(6) | z(6), z(3) | y(5) | x(6), y(3) | x(5) | z(5), x(4) | y(4) | z(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(6) | z(7), x(2) | y(6) | z(6), z(3) | x(5) | y(5), y(3) | x(4) | z(5), x(3) | y(4) | z(4), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(6) | z(6), x(2) | z(5) | y(6), z(2) | x(5) | y(5), y(3) | x(4) | z(4), x(3) | z(3) | y(4), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(6) | z(6), x(2) | y(5) | z(5), z(2) | y(4) | x(5), y(2) | x(4) | z(4), x(3) | y(3) | z(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(5) | z(6), x(1) | y(5) | z(5), z(2) | x(4) | y(4), y(2) | x(3) | z(4), x(2) | y(3) | z(3), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), z(1), y(1), x(2), z(2), y(2) | x(8) | z(8), x(3) | y(7) | z(7), z(3) | y(6) | x(7), y(3) | x(6) | z(6), x(4) | y(5) | z(5), y(4) | z(4) | x(5), y(4), x(5)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2) | x(7) | z(8), x(2) | y(7) | z(7), z(3) | x(6) | y(6), y(3) | x(5) | z(6), x(3) | y(5) | z(5), x(4) | y(4) | z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), z(0), y(1), x(1), z(1), y(2) | x(7) | z(7), x(2) | z(6) | y(7), z(2) | x(6) | y(6), y(3) | x(5) | z(5), x(3) | z(4) | y(5), z(3) | x(4) | y(4), y(4), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), z(0), y(0), x(1), z(1), y(1) | x(7) | z(7), x(2) | y(6) | z(6), z(2) | y(5) | x(6), y(2) | x(5) | z(5), x(3) | y(4) | z(4), y(3) | z(3) | x(4), y(3), x(4)]
    },
    // GFX10_SW_64K_S3_X_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_64K_S3_X @ RbPlus
    Pattern { swizzle: Swizzle(25), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, z(0), y(0), x(0), z(1), y(1) | x(6) | z(7), x(1) | y(6) | z(6), z(2) | x(5) | y(5), y(2) | x(4) | z(5), x(2) | y(4) | z(4), x(3) | y(3) | z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(2), x(2), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(2), x(2), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 0, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), x(4) | y(4), y(2), z(3), y(3), x(3), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), x(4) | y(4), y(2), z(3), y(3), x(2), z(4), y(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), x(4) | y(4), y(2), z(2), y(3), x(2), z(3), y(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), x(4) | y(4), y(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), y(1) | x(4) | y(4), x(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[5]: 2 pipes (1-2 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), x(4) | y(4), y(2), z(3), y(3), x(3), z(4), y(4), x(5)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[6]: 2 pipes (1-2 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), x(4) | y(4), y(2), z(3), y(3), x(2), z(4), y(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[7]: 2 pipes (1-2 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), x(4) | y(4), y(2), z(2), y(3), x(2), z(3), y(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[8]: 2 pipes (1-2 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), x(4) | y(4), y(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[9]: 2 pipes (1-2 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 1, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), y(1) | x(4) | y(4), x(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(5) | y(5), x(4) | y(4), y(2), z(3), y(3), x(3), z(4), x(5)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(5) | y(5), x(4) | y(4), y(2), z(3), y(3), x(2), z(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(5) | y(5), x(4) | y(4), y(2), z(2), y(3), x(2), z(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(5) | y(5), x(4) | y(4), y(1), z(2), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 0 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(5) | y(5), y(1) | x(4) | y(4), x(1), z(2), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[10]: 4 pipes (1-2 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(5) | y(5), x(4) | y(4), y(2), z(3), y(3), x(3), z(4), x(5)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[11]: 4 pipes (1-2 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(5) | y(5), x(4) | y(4), y(2), z(3), y(3), x(2), z(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[12]: 4 pipes (1-2 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(5) | y(5), x(4) | y(4), y(2), z(2), y(3), x(2), z(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[13]: 4 pipes (1-2 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(5) | y(5), x(4) | y(4), y(1), z(2), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[14]: 4 pipes (1-2 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(5) | y(5), y(1) | x(4) | y(4), x(1), z(2), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[15]: 8 pipes (2 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(5) | y(5), x(4) | y(4), z(3) | x(5), y(2), y(3), x(3), z(4), x(5)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[16]: 8 pipes (2 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(5) | y(5), x(4) | y(4), z(3) | x(5), y(2), y(3), x(2), z(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[17]: 8 pipes (2 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(5) | y(5), x(4) | y(4), z(2) | x(5), y(2), y(3), x(2), z(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[18]: 8 pipes (2 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(5) | y(5), x(4) | y(4), z(2) | x(5), y(1), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[19]: 8 pipes (2 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 1 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(5) | y(5), y(1) | x(4) | y(4), z(2) | x(5), x(1), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[20]: 4 pipes (4 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(6) | y(6), x(4) | y(4), y(2), y(3), z(3), x(3), z(4), x(5) | y(5)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[21]: 4 pipes (4 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(6) | y(6), x(4) | y(4), z(3), y(3), x(2), z(4), x(3), y(2) | x(5) | y(5)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[22]: 4 pipes (4 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(6) | y(6), x(4) | y(4), z(2), y(3), x(2), z(3), x(3), y(2) | x(5) | y(5)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[23]: 4 pipes (4 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(6) | y(6), x(4) | y(4), z(2), y(2), x(2), y(3), x(3), y(1) | x(5) | y(5)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[24]: 4 pipes (4 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 2, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(6) | y(6), y(1) | x(4) | y(4), z(2), y(2), x(2), y(3), x(3), x(1) | x(5) | y(5)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[25]: 8 pipes (4 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(6) | y(6), x(4) | y(4), x(5) | y(5), y(2), y(3), z(3), x(3), z(4)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[26]: 8 pipes (4 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(6) | y(6), x(4) | y(4), y(2) | x(5) | y(5), z(3), y(3), x(2), z(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[27]: 8 pipes (4 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(6) | y(6), x(4) | y(4), y(2) | x(5) | y(5), z(2), y(3), x(2), z(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[28]: 8 pipes (4 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(6) | y(6), x(4) | y(4), y(1) | x(5) | y(5), z(2), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[29]: 8 pipes (4 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_S), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(6) | y(6), y(1) | x(4) | y(4), x(1) | x(5) | y(5), z(2), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[30]: 16 pipes (4 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(6) | y(6), x(4) | y(4), x(5) | y(5), z(3) | x(6), y(2), y(3), x(3), z(4)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[31]: 16 pipes (4 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(6) | y(6), x(4) | y(4), y(2) | x(5) | y(5), z(3) | x(6), y(3), x(2), z(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[32]: 16 pipes (4 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(6) | y(6), x(4) | y(4), y(2) | x(5) | y(5), z(2) | x(6), y(3), x(2), z(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[33]: 16 pipes (4 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(6) | y(6), x(4) | y(4), y(1) | x(5) | y(5), z(2) | x(6), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[34]: 16 pipes (4 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 2 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(6) | y(6), y(1) | x(4) | y(4), x(1) | x(5) | y(5), z(2) | x(6), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[35]: 8 pipes (8 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(7) | y(7), x(4) | y(4), y(2) | y(5) | x(6), y(3), z(3), x(3), z(4), x(5) | y(6)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[36]: 8 pipes (8 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(7) | y(7), x(4) | y(4), y(2) | y(5) | x(6), y(3), x(2), z(4), x(3), z(3) | x(5) | y(6)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[37]: 8 pipes (8 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(7) | y(7), x(4) | y(4), y(2) | y(5) | x(6), y(3), x(2), z(3), x(3), z(2) | x(5) | y(6)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[38]: 8 pipes (8 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(7) | y(7), x(4) | y(4), y(1) | y(5) | x(6), y(2), x(2), y(3), x(3), z(2) | x(5) | y(6)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[39]: 8 pipes (8 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 3, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(7) | y(7), y(1) | x(4) | y(4), x(1) | y(5) | x(6), y(2), x(2), y(3), x(3), z(2) | x(5) | y(6)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[40]: 16 pipes (8 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(7) | y(7), x(4) | y(4), y(2) | y(5) | x(6), x(5) | y(6), y(3), z(3), x(3), z(4)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[41]: 16 pipes (8 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(7) | y(7), x(4) | y(4), y(2) | y(5) | x(6), z(3) | x(5) | y(6), y(3), x(2), z(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[42]: 16 pipes (8 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(7) | y(7), x(4) | y(4), y(2) | y(5) | x(6), z(2) | x(5) | y(6), y(3), x(2), z(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[43]: 16 pipes (8 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(7) | y(7), x(4) | y(4), y(1) | y(5) | x(6), z(2) | x(5) | y(6), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[44]: 16 pipes (8 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 3 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(7) | y(7), y(1) | x(4) | y(4), x(1) | y(5) | x(6), z(2) | x(5) | y(6), y(2), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[45]: 32 pipes (8 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(7) | y(7), x(4) | y(4), y(2) | y(5) | x(6), x(5) | y(6), z(3) | x(7), y(3), x(3), z(4)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[46]: 32 pipes (8 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(7) | y(7), x(4) | y(4), y(2) | y(5) | x(6), y(3) | x(5) | y(6), z(3) | x(7), x(2), z(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[47]: 32 pipes (8 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(7) | y(7), x(4) | y(4), y(2) | y(5) | x(6), y(3) | x(5) | y(6), z(2) | x(7), x(2), z(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[48]: 32 pipes (8 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(7) | y(7), x(4) | y(4), y(1) | y(5) | x(6), y(2) | x(5) | y(6), z(2) | x(7), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[49]: 32 pipes (8 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes::SERIES_X), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(7) | y(7), y(1) | x(4) | y(4), x(1) | y(5) | x(6), y(2) | x(5) | y(6), z(2) | x(7), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[50]: 16 pipes (16 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(8) | y(8), x(4) | y(4), y(2) | y(5) | x(7), x(5) | y(7), z(3), x(3), z(4), y(3) | x(6) | y(6)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[51]: 16 pipes (16 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(8) | y(8), x(4) | y(4), y(2) | y(5) | x(7), z(3) | x(5) | y(7), x(2), z(4), x(3), y(3) | x(6) | y(6)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[52]: 16 pipes (16 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(8) | y(8), x(4) | y(4), y(2) | y(5) | x(7), z(2) | x(5) | y(7), x(2), z(3), x(3), y(3) | x(6) | y(6)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[53]: 16 pipes (16 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(8) | y(8), x(4) | y(4), y(1) | y(5) | x(7), z(2) | x(5) | y(7), x(2), y(3), x(3), y(2) | x(6) | y(6)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[54]: 16 pipes (16 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 4, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(8) | y(8), y(1) | x(4) | y(4), x(1) | y(5) | x(7), z(2) | x(5) | y(7), x(2), y(3), x(3), y(2) | x(6) | y(6)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[55]: 32 pipes (16 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(8) | y(8), x(4) | y(4), y(2) | y(5) | x(7), x(5) | y(7), y(3) | x(6) | y(6), z(3), x(3), z(4)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[56]: 32 pipes (16 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(8) | y(8), x(4) | y(4), y(2) | y(5) | x(7), z(3) | x(5) | y(7), y(3) | x(6) | y(6), x(2), z(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[57]: 32 pipes (16 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(8) | y(8), x(4) | y(4), y(2) | y(5) | x(7), z(2) | x(5) | y(7), y(3) | x(6) | y(6), x(2), z(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[58]: 32 pipes (16 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(8) | y(8), x(4) | y(4), y(1) | y(5) | x(7), z(2) | x(5) | y(7), y(2) | x(6) | y(6), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[59]: 32 pipes (16 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(8) | y(8), y(1) | x(4) | y(4), x(1) | y(5) | x(7), z(2) | x(5) | y(7), y(2) | x(6) | y(6), x(2), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[60]: 64 pipes (16 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(8) | y(8), x(4) | y(4), y(2) | y(5) | x(7), x(5) | y(7), y(3) | x(6) | y(6), z(3) | x(8), x(3), z(4)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[61]: 64 pipes (16 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(8) | y(8), x(4) | y(4), y(2) | y(5) | x(7), y(3) | x(5) | y(7), x(2) | x(6) | y(6), z(3) | x(8), z(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[62]: 64 pipes (16 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(8) | y(8), x(4) | y(4), y(2) | y(5) | x(7), y(3) | x(5) | y(7), x(2) | x(6) | y(6), z(2) | x(8), z(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[63]: 64 pipes (16 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(8) | y(8), x(4) | y(4), y(1) | y(5) | x(7), y(2) | x(5) | y(7), x(2) | x(6) | y(6), z(2) | x(8), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[64]: 64 pipes (16 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 4 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(8) | y(8), y(1) | x(4) | y(4), x(1) | y(5) | x(7), y(2) | x(5) | y(7), x(2) | x(6) | y(6), z(2) | x(8), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[65]: 32 pipes (32 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(9) | y(9), x(4) | y(4), y(2) | y(5) | x(8), x(5) | y(8), y(3) | y(6) | x(7), x(3), z(4), z(3) | x(6) | y(7)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[66]: 32 pipes (32 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(9) | y(9), x(4) | y(4), y(2) | y(5) | x(8), z(3) | x(5) | y(8), y(3) | y(6) | x(7), z(4), x(3), x(2) | x(6) | y(7)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[67]: 32 pipes (32 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(9) | y(9), x(4) | y(4), y(2) | y(5) | x(8), z(2) | x(5) | y(8), y(3) | y(6) | x(7), z(3), x(3), x(2) | x(6) | y(7)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[68]: 32 pipes (32 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(9) | y(9), x(4) | y(4), y(1) | y(5) | x(8), z(2) | x(5) | y(8), y(2) | y(6) | x(7), y(3), x(3), x(2) | x(6) | y(7)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[69]: 32 pipes (32 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 5, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(9) | y(9), y(1) | x(4) | y(4), x(1) | y(5) | x(8), z(2) | x(5) | y(8), y(2) | y(6) | x(7), y(3), x(3), x(2) | x(6) | y(7)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[70]: 64 pipes (32 PKRs) 1 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(4) | x(9) | y(9), x(4) | y(4), y(2) | y(5) | x(8), x(5) | y(8), y(3) | y(6) | x(7), z(3) | x(6) | y(7), x(3), z(4)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[71]: 64 pipes (32 PKRs) 2 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(4) | x(9) | y(9), x(4) | y(4), y(2) | y(5) | x(8), z(3) | x(5) | y(8), y(3) | y(6) | x(7), x(2) | x(6) | y(7), z(4), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[72]: 64 pipes (32 PKRs) 4 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(4) | x(9) | y(9), x(4) | y(4), y(2) | y(5) | x(8), z(2) | x(5) | y(8), y(3) | y(6) | x(7), x(2) | x(6) | y(7), z(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[73]: 64 pipes (32 PKRs) 8 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), z(3) | y(4) | x(9) | y(9), x(4) | y(4), y(1) | y(5) | x(8), z(2) | x(5) | y(8), y(2) | y(6) | x(7), x(2) | x(6) | y(7), y(3), x(3)]
    },
    // GFX10_SW_64K_D3_X_RBPLUS_PATINFO[74]: 64 pipes (32 PKRs) 16 bpe @ SW_64K_D3_X @ RbPlus
    Pattern { swizzle: Swizzle(26), thick: true, gfx11: false, pipes: Some(Pipes { pipes_log2: 6, packers_log2: 5 }), element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), z(3) | y(4) | x(9) | y(9), y(1) | x(4) | y(4), x(1) | y(5) | x(8), z(2) | x(5) | y(8), y(2) | y(6) | x(7), x(2) | x(6) | y(7), y(3), x(3)]
    },
    // GFX11_SW_256_D_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_256_D @ Navi3x
    Pattern { swizzle: Swizzle(2), thick: false, gfx11: true, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), y(0), x(2), y(1), y(2), x(3), y(3)]
    },
    // GFX11_SW_256_D_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_256_D @ Navi3x
    Pattern { swizzle: Swizzle(2), thick: false, gfx11: true, pipes: None, element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3)]
    },
    // GFX11_SW_256_D_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_256_D @ Navi3x
    Pattern { swizzle: Swizzle(2), thick: false, gfx11: true, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2)]
    },
    // GFX11_SW_256_D_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_256_D @ Navi3x
    Pattern { swizzle: Swizzle(2), thick: false, gfx11: true, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1)]
    },
    // GFX11_SW_256_D_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_256_D @ Navi3x
    Pattern { swizzle: Swizzle(2), thick: false, gfx11: true, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1)]
    },
    // GFX11_SW_4K_D_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_4K_D @ Navi3x
    Pattern { swizzle: Swizzle(6), thick: false, gfx11: true, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), y(0), x(2), y(1), y(2), x(3), y(3), y(4), x(4), y(5), x(5)]
    },
    // GFX11_SW_4K_D_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_4K_D @ Navi3x
    Pattern { swizzle: Swizzle(6), thick: false, gfx11: true, pipes: None, element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), x(4), y(4), x(5)]
    },
    // GFX11_SW_4K_D_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_4K_D @ Navi3x
    Pattern { swizzle: Swizzle(6), thick: false, gfx11: true, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(3), x(3), y(4), x(4)]
    },
    // GFX11_SW_4K_D_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_4K_D @ Navi3x
    Pattern { swizzle: Swizzle(6), thick: false, gfx11: true, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3), x(4)]
    },
    // GFX11_SW_4K_D_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_4K_D @ Navi3x
    Pattern { swizzle: Swizzle(6), thick: false, gfx11: true, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3), x(3)]
    },
    // GFX11_SW_64K_D_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_D @ Navi3x
    Pattern { swizzle: Swizzle(10), thick: false, gfx11: true, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), y(0), x(2), y(1), y(2), x(3), y(3), y(4), x(4), y(5), x(5), y(6), x(6), y(7), x(7)]
    },
    // GFX11_SW_64K_D_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_D @ Navi3x
    Pattern { swizzle: Swizzle(10), thick: false, gfx11: true, pipes: None, element_log2: 1, bits: &[
        0, x(0), y(0), x(1), y(1), x(2), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6), y(6), x(7)]
    },
    // GFX11_SW_64K_D_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_D @ Navi3x
    Pattern { swizzle: Swizzle(10), thick: false, gfx11: true, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), y(1), x(2), y(2), y(3), x(3), y(4), x(4), y(5), x(5), y(6), x(6)]
    },
    // GFX11_SW_64K_D_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_D @ Navi3x
    Pattern { swizzle: Swizzle(10), thick: false, gfx11: true, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), x(1), x(2), y(1), y(2), x(3), y(3), x(4), y(4), x(5), y(5), x(6)]
    },
    // GFX11_SW_64K_D_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_D @ Navi3x
    Pattern { swizzle: Swizzle(10), thick: false, gfx11: true, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), y(0), x(1), y(1), y(2), x(2), y(3), x(3), y(4), x(4), y(5), x(5)]
    },
    // GFX11_SW_4K_S3_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_4K_S3 @ Navi3x
    Pattern { swizzle: Swizzle(5), thick: true, gfx11: true, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(2), x(3), z(3), y(3)]
    },
    // GFX11_SW_4K_S3_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_4K_S3 @ Navi3x
    Pattern { swizzle: Swizzle(5), thick: true, gfx11: true, pipes: None, element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(2), x(2), z(3), y(3)]
    },
    // GFX11_SW_4K_S3_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_4K_S3 @ Navi3x
    Pattern { swizzle: Swizzle(5), thick: true, gfx11: true, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(2), x(2), z(2), y(3)]
    },
    // GFX11_SW_4K_S3_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_4K_S3 @ Navi3x
    Pattern { swizzle: Swizzle(5), thick: true, gfx11: true, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), y(1), x(2), z(2), y(2)]
    },
    // GFX11_SW_4K_S3_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_4K_S3 @ Navi3x
    Pattern { swizzle: Swizzle(5), thick: true, gfx11: true, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2)]
    },
    // GFX11_SW_64K_S3_PATINFO[0]: 1 pipes (1 PKRs) 1 bpe @ SW_64K_S3 @ Navi3x
    Pattern { swizzle: Swizzle(9), thick: true, gfx11: true, pipes: None, element_log2: 0, bits: &[
        x(0), x(1), z(0), y(0), y(1), z(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4), z(4), y(4), x(5)]
    },
    // GFX11_SW_64K_S3_PATINFO[1]: 1 pipes (1 PKRs) 2 bpe @ SW_64K_S3 @ Navi3x
    Pattern { swizzle: Swizzle(9), thick: true, gfx11: true, pipes: None, element_log2: 1, bits: &[
        0, x(0), z(0), y(0), x(1), z(1), y(1), z(2), y(2), x(2), z(3), y(3), x(3), z(4), y(4), x(4)]
    },
    // GFX11_SW_64K_S3_PATINFO[2]: 1 pipes (1 PKRs) 4 bpe @ SW_64K_S3 @ Navi3x
    Pattern { swizzle: Swizzle(9), thick: true, gfx11: true, pipes: None, element_log2: 2, bits: &[
        0, 0, x(0), y(0), x(1), z(0), y(1), z(1), y(2), x(2), z(2), y(3), x(3), z(3), y(4), x(4)]
    },
    // GFX11_SW_64K_S3_PATINFO[3]: 1 pipes (1 PKRs) 8 bpe @ SW_64K_S3 @ Navi3x
    Pattern { swizzle: Swizzle(9), thick: true, gfx11: true, pipes: None, element_log2: 3, bits: &[
        0, 0, 0, x(0), y(0), z(0), x(1), z(1), y(1), x(2), z(2), y(2), x(3), z(3), y(3), x(4)]
    },
    // GFX11_SW_64K_S3_PATINFO[4]: 1 pipes (1 PKRs) 16 bpe @ SW_64K_S3 @ Navi3x
    Pattern { swizzle: Swizzle(9), thick: true, gfx11: true, pipes: None, element_log2: 4, bits: &[
        0, 0, 0, 0, x(0), z(0), y(0), z(1), y(1), x(1), z(2), y(2), x(2), z(3), y(3), x(3)]
    },
];
