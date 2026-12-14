pub const BINDING_GLOBALS: u32 = 0;

pub const BINDING_SAMPLERS: u32 = 1;

pub const BINDING_SAMPLED_BASE: u32 = 2;

pub const BINDING_STORAGE_BASE: u32 = 29;

pub const TOTAL_BINDINGS: u32 = 64;

/// Set 0 Binding 64, only with a top level bound by slot: a storage buffer of [`TOP_LEVEL_ROWS`] `u64` keys (see [`top_level_key`]); 0 is a free row.
pub const BINDING_TOP_LEVEL_KEYS: u32 = 64;

pub const BINDING_TOP_LEVELS: u32 = 65;

/// Rows of the top-level table: a power of two, since a top level is found by hashed probing; a tour has about 5 live top levels at a time.
pub const TOP_LEVEL_ROWS: u32 = 1024;

/// Elements of [`BINDING_TOP_LEVELS`]: written from the host, so one a key stopped naming is held for the retire lag before it is given again.
pub const TOP_LEVEL_STRUCTURES: u32 = 4096;

pub const TOP_LEVEL_KEY_ELEMENT_BITS: u32 = 16;

const _: () = assert!(TOP_LEVEL_STRUCTURES <= 1 << TOP_LEVEL_KEY_ELEMENT_BITS);

/// The key of the top level at title address `va` with `element`: `(va >> 8) << 16 | element`; never 0 at a non-zero address (256-byte aligned, below `1 << 56`).
pub const fn top_level_key(va: u64, element: u32) -> u64 {
    ((va >> TOP_LEVEL_HASH_SHIFT_IN) << TOP_LEVEL_KEY_ELEMENT_BITS) | element as u64
}

/// Rows a top level may take from its home row on, wrapping: the programs probe this many keys at most.
pub const TOP_LEVEL_PROBE: u32 = 8;

/// The home row of `va`: `((va >> 8) * 0x9E3779B97F4A7C15) >> 54`, wrapping in 64 bits; the host and the programs (`rayquery::emit`) must compute it the same.
pub const fn top_level_home(va: u64) -> u32 {
    (((va >> TOP_LEVEL_HASH_SHIFT_IN).wrapping_mul(TOP_LEVEL_HASH_MUL)) >> TOP_LEVEL_HASH_SHIFT_OUT) as u32
}

pub const TOP_LEVEL_HASH_SHIFT_IN: u32 = 8;
pub const TOP_LEVEL_HASH_MUL: u64 = 0x9E37_79B9_7F4A_7C15;
pub const TOP_LEVEL_HASH_SHIFT_OUT: u32 = 54;

const _: () = assert!(TOP_LEVEL_ROWS == 1 << (64 - TOP_LEVEL_HASH_SHIFT_OUT));
const _: () = assert!(TOP_LEVEL_PROBE <= TOP_LEVEL_ROWS);

pub const TOTAL_BINDINGS_WITH_TOP_LEVELS: u32 = 66;

pub const MAX_SAMPLERS: u32 = 16_384;

pub const MAX_SAMPLED_IMAGES: u32 = 262_144;

pub const MAX_STORAGE_IMAGES: u32 = 16_384;

#[inline]
pub const fn sampled_binding_capacity(num_class: u32, sdim: u32) -> u32 {
    match (num_class, sdim) {
        (NUM_F32, SDIM_2D) => 262_144,
        (NUM_U32, SDIM_2D)
        | (NUM_I32, SDIM_2D)
        | (NUM_F32, SDIM_2D_ARRAY)
        | (NUM_F32, SDIM_3D)
        | (NUM_F32, SDIM_CUBE)
        | (NUM_F32, SDIM_CUBE_ARRAY) => 32_768,
        _ => 16_384,
    }
}

#[inline]
pub const fn total_sampled_image_descriptors() -> u32 {
    let mut total = 0;
    let mut nc = 0;
    while nc < NUM_COUNT {
        let mut sdim = 0;
        while sdim < SDIM_COUNT {
            total += sampled_binding_capacity(nc, sdim);
            sdim += 1;
        }
        nc += 1;
    }
    total
}

pub const SDIM_1D: u32 = 0;
pub const SDIM_2D: u32 = 1;
pub const SDIM_3D: u32 = 2;
pub const SDIM_CUBE: u32 = 3;
pub const SDIM_1D_ARRAY: u32 = 4;
pub const SDIM_2D_ARRAY: u32 = 5;
pub const SDIM_CUBE_ARRAY: u32 = 6;
pub const SDIM_2DMS: u32 = 7;
pub const SDIM_2DMS_ARRAY: u32 = 8;
pub const SDIM_COUNT: u32 = 9;

pub const UDIM_1D: u32 = 0;
pub const UDIM_2D: u32 = 1;
pub const UDIM_3D: u32 = 2;
pub const UDIM_1D_ARRAY: u32 = 3;
pub const UDIM_2D_ARRAY: u32 = 4;
pub const UDIM_2DMS: u32 = 5;
pub const UDIM_2DMS_ARRAY: u32 = 6;
pub const UDIM_COUNT: u32 = 7;

pub const NUM_F32: u32 = 0;
pub const NUM_U32: u32 = 1;
pub const NUM_I32: u32 = 2;
pub const NUM_COUNT: u32 = 3;

pub const UFAM_F32_UNKNOWN: u32 = 0;
pub const UFAM_U32_UNKNOWN: u32 = 1;
pub const UFAM_I32_UNKNOWN: u32 = 2;
pub const UFAM_R32UI: u32 = 3;
pub const UFAM_R32I: u32 = 4;
pub const UFAM_COUNT: u32 = 5;

#[inline]
pub const fn sampled_binding(num_class: u32, sdim: u32) -> u32 {
    BINDING_SAMPLED_BASE + num_class * SDIM_COUNT + sdim
}

#[inline]
pub const fn storage_binding(ufam: u32, udim: u32) -> u32 {
    BINDING_STORAGE_BASE + ufam * UDIM_COUNT + udim
}

pub const IMG_MAGIC_HI: u32 = 0x4E56;

/// Bit flags in the lower 16 bits of an indexed image handle's `w[0]`:
/// - bits `0..4`: `sdim` (`0..=8`)
/// - bits `4..6`: `num_class` (`0=f32, 1=u32, 2=i32`)
/// - bit  `6`: `is_uav`
/// - bit  `7`: `is_cube_array`
/// - bit  `8`: `is_r32_atomic` (true when `atomic_slot` is populated)
pub const IMG_FLAG_IS_UAV: u32 = 1 << 6;
pub const IMG_FLAG_IS_CUBE_ARRAY: u32 = 1 << 7;
pub const IMG_FLAG_IS_R32_ATOMIC: u32 = 1 << 8;

pub const SAMP_MAGIC: u32 = 0x4E53_5052;

pub const CODE_TABLE_INLINE_DWORDS: usize = 256;

pub const CODE_DIR_CAPACITY: u32 = 4096;

pub const CODE_DIR_MAX_PROBES: u32 = 64;

/// Single 16-byte entry in the BDA code-table directory pointed to by `RuntimeGlobals.code_dir_va`.
/// `key == 0` marks an empty slot; non-zero `key` publishes `base_va` (written before `key` with Release).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CodeDirEntry {
    pub key: u64,
    pub base_va: u64,
}

pub fn code_table_key(words: &[u32]) -> u64 {
    #[inline]
    fn sip_round(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
        *v0 = v0.wrapping_add(*v1);
        *v1 = v1.rotate_left(13) ^ *v0;
        *v0 = v0.rotate_left(32);
        *v2 = v2.wrapping_add(*v3);
        *v3 = v3.rotate_left(16) ^ *v2;
        *v0 = v0.wrapping_add(*v3);
        *v3 = v3.rotate_left(21) ^ *v0;
        *v2 = v2.wrapping_add(*v1);
        *v1 = v1.rotate_left(17) ^ *v2;
        *v2 = v2.rotate_left(32);
    }
    let k0: u64 = 0x4E56_4344_5442_4C31;
    let k1: u64 = 0x5045_4E47_5649_4E31;
    let mut v0 = 0x736f_6d65_7073_6575u64 ^ k0;
    let mut v1 = 0x646f_7261_6e64_6f6du64 ^ k1;
    let mut v2 = 0x6c79_6765_6e65_7261u64 ^ k0;
    let mut v3 = 0x7465_6462_7974_6573u64 ^ k1;

    let absorb = |m: u64, v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64| {
        *v3 ^= m;
        sip_round(v0, v1, v2, v3);
        sip_round(v0, v1, v2, v3);
        *v0 ^= m;
    };

    absorb(words.len() as u64, &mut v0, &mut v1, &mut v2, &mut v3);
    let mut chunks = words.chunks_exact(2);
    for pair in &mut chunks {
        let m = u64::from(pair[0]) | (u64::from(pair[1]) << 32);
        absorb(m, &mut v0, &mut v1, &mut v2, &mut v3);
    }
    let mut last = ((words.len() as u64).wrapping_mul(4)) << 56;
    if let Some(&w0) = chunks.remainder().first() {
        last |= u64::from(w0);
    }
    absorb(last, &mut v0, &mut v1, &mut v2, &mut v3);

    v2 ^= 0xff;
    for _ in 0..4 {
        sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    }
    let h = v0 ^ v1 ^ v2 ^ v3;
    if h == 0 { 1 } else { h }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RuntimeGlobals {
    pub arena_gpu_va: u64,
    pub space_size: u64,
    pub flags: u32,
    pub _pad: u32,
    pub code_dir_va: u64,
    pub code_dir_mask: u32,
    pub _pad2: u32,
}

#[inline]
pub const fn encode_image_handle(
    sdim: u32,
    num_class: u32,
    is_uav: bool,
    is_cube_array: bool,
    srv_slot: u32,
    uav_slot: u32,
    atomic_slot: u32,
) -> [u32; 8] {
    let mut w0 = (IMG_MAGIC_HI << 16) | (sdim & 0xF) | ((num_class & 3) << 4);
    if is_uav {
        w0 |= IMG_FLAG_IS_UAV;
    }
    if is_cube_array {
        w0 |= IMG_FLAG_IS_CUBE_ARRAY;
    }
    if atomic_slot != 0 {
        w0 |= IMG_FLAG_IS_R32_ATOMIC;
    }
    [w0, srv_slot, uav_slot, atomic_slot, 0, 0, 0, 0]
}

#[inline]
pub const fn encode_sampler_handle(sampler_slot: u32) -> [u32; 4] {
    [SAMP_MAGIC, sampler_slot, 0, 0]
}

/// Word 4 of a sampled-image handle: the view's MIN_LOD relative to its first level, u4.8 in bits
/// 0-11 (`VK_EXT_image_view_min_lod` clamps the card's samples to it). 0 for no clamp.
pub const IMG_MIN_LOD_WORD: usize = 4;

pub const fn encode_sampler_handle_lod(sampler_slot: u32, lod: [u32; 2]) -> [u32; 4] {
    [SAMP_MAGIC, sampler_slot, lod[0], lod[1]]
}

/// Words 2 and 3 of an indexed sampler handle as the console's S# encodes them: word 2 = MIN_LOD (u4.8, bits 0-11) | MAX_LOD (u4.8, bits 12-23);
/// word 3 = LOD_BIAS (s6.8, bits 0-13) | unnormalized coordinates (bit 31).
pub const fn sampler_lod_words(
    min_lod_u48: u32,
    max_lod_u48: u32,
    bias_s68: u32,
    unnormalized: bool,
) -> [u32; 2] {
    [
        (min_lod_u48 & 0xFFF) | ((max_lod_u48 & 0xFFF) << 12),
        (bias_s68 & 0x3FFF) | ((unnormalized as u32) << 31),
    ]
}

pub const fn sampler_lod_words_from_ssharp(w: [u32; 4]) -> [u32; 2] {
    let min = w[1] & 0xFFF;
    let max = if (w[2] >> 26) & 3 == 0 {
        min
    } else {
        (w[1] >> 12) & 0xFFF
    };
    if (w[0] >> 15) & 1 != 0 {
        sampler_lod_words(0, 0, 0, true)
    } else {
        sampler_lod_words(min, max, w[2] & 0x3FFF, false)
    }
}

#[inline]
pub const fn dxgi_numeric_class(dxgi: u32) -> u32 {
    match dxgi {
        3 | 7 | 12 | 17 | 19 | 22 | 25 | 30 | 36 | 42 | 44 | 47 | 50 | 57 | 62 | 120 | 191 => {
            NUM_U32
        }
        4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => NUM_I32,
        _ => NUM_F32,
    }
}

#[inline]
pub const fn view_type_to_sdim(view_type: u32, multisampled: bool) -> u32 {
    match (view_type, multisampled) {
        (0, _) => SDIM_1D,
        (1, false) => SDIM_2D,
        (1, true) => SDIM_2DMS,
        (2, _) => SDIM_3D,
        (3, _) => SDIM_CUBE,
        (4, _) => SDIM_1D_ARRAY,
        (5, false) => SDIM_2D_ARRAY,
        (5, true) => SDIM_2DMS_ARRAY,
        (6, _) => SDIM_CUBE_ARRAY,
        _ => SDIM_2D,
    }
}

/// Maps an `SDIM_*` index to a `UDIM_*` index (`0..7`) for storage images.
/// Cube / CubeArray map to 2DArray because Vulkan storage images do not use Cube views.
#[inline]
pub const fn sdim_to_udim(sdim: u32) -> u32 {
    match sdim {
        SDIM_1D => UDIM_1D,
        SDIM_2D => UDIM_2D,
        SDIM_3D => UDIM_3D,
        SDIM_1D_ARRAY => UDIM_1D_ARRAY,
        SDIM_2D_ARRAY | SDIM_CUBE | SDIM_CUBE_ARRAY => UDIM_2D_ARRAY,
        SDIM_2DMS => UDIM_2DMS,
        SDIM_2DMS_ARRAY => UDIM_2DMS_ARRAY,
        _ => UDIM_2D,
    }
}

#[inline]
pub const fn gfx10_dim_to_sdim(dim: u8, is_cube_array: bool) -> u32 {
    match dim & 7 {
        0 => SDIM_1D,
        1 => SDIM_2D,
        2 => SDIM_3D,
        3 => {
            if is_cube_array {
                SDIM_CUBE_ARRAY
            } else {
                SDIM_CUBE
            }
        }
        4 => SDIM_1D_ARRAY,
        5 => SDIM_2D_ARRAY,
        6 => SDIM_2DMS,
        7 => SDIM_2DMS_ARRAY,
        _ => SDIM_2D,
    }
}

#[inline]
pub const fn gfx10_dim_to_udim(dim: u8) -> u32 {
    sdim_to_udim(gfx10_dim_to_sdim(dim, false))
}

const _: () = {
    assert!(sampled_binding(NUM_COUNT - 1, SDIM_COUNT - 1) == BINDING_STORAGE_BASE - 1);
    assert!(storage_binding(UFAM_COUNT - 1, UDIM_COUNT - 1) == TOTAL_BINDINGS - 1);
    assert!(size_of::<RuntimeGlobals>() == 40);
    assert!(size_of::<CodeDirEntry>() == 16);
    assert!(CODE_DIR_CAPACITY.is_power_of_two());
};

#[cfg(test)]
mod top_level_tests {
    use super::*;

    #[test]
    fn a_key_holds_the_address_above_the_alignment_and_the_element_below() {
        let key = top_level_key(0xd_deea_4b00, 0xfff);
        assert_eq!(key, 0xdde_ea4b_0fff);
        assert_eq!(key >> TOP_LEVEL_KEY_ELEMENT_BITS, 0xd_deea_4b00 >> 8);
        assert_eq!(key & 0xffff, 0xfff);
        assert_ne!(top_level_key(0x100, 0), 0);
        assert_ne!(top_level_key(0x100, 1), top_level_key(0x200, 1));
    }

    #[test]
    fn the_home_row_is_in_range_and_depends_on_the_address_above_the_alignment() {
        for va in [0u64, 0x100, 0x1_0000, 0x7fff_ffff_ff00, u64::MAX] {
            assert!(top_level_home(va) < TOP_LEVEL_ROWS);
        }
        // Table values: the hash is part of the ABI with the programs.
        assert_eq!(top_level_home(0), 0);
        assert_eq!(top_level_home(0x100), (0x9E37_79B9_7F4A_7C15u64 >> 54) as u32);
        assert_eq!(top_level_home(0x1ff), top_level_home(0x100), "the low 8 bits are dropped");
        assert_eq!(
            top_level_home(0x2_0000),
            ((0x200u64.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 54) as u32
        );
    }
}
