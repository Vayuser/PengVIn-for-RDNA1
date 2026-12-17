use crate::vk::ffi::*;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct XboxBuildInputs {
    pub kind: u32,
    pub flags: u32,
    pub num_descs: u32,
    pub descs_layout: u32,
    pub descs: u64,
}
const _: () = assert!(size_of::<XboxBuildInputs>() == 0x18);

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct XboxGeometryDesc {
    pub kind: u32,
    pub flags: u32,
    pub data: [u64; 6],
}
const _: () = assert!(size_of::<XboxGeometryDesc>() == 0x38);

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct XboxBuildDesc {
    pub dest_va: u64,
    pub inputs: XboxBuildInputs,
    pub source_va: u64,
    pub scratch_va: u64,
}
const _: () = assert!(size_of::<XboxBuildDesc>() == 0x30);

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct XboxPostbuildDesc {
    pub dest_buffer: u64,
    pub info_type: u32,
    pub _pad: u32,
}
const _: () = assert!(size_of::<XboxPostbuildDesc>() == 0x10);

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct XboxBatchedBuildDesc2 {
    pub desc: XboxBuildDesc,
    pub num_postbuild_info_descs: u32,
    pub _pad: u32,
    pub postbuild_info_descs: *const XboxPostbuildDesc,
    pub stream_desc: [u64; 2],
}
const _: () = assert!(size_of::<XboxBatchedBuildDesc2>() == 0x50);

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct XboxPrebuildInfo {
    pub result_data_max_size: u64,
    pub scratch_data_size: u64,
    pub update_scratch_data_size: u64,
}
const _: () = assert!(size_of::<XboxPrebuildInfo>() == 0x18);

pub const D3D12_AS_TYPE_TOP_LEVEL: u32 = 0;
pub const D3D12_AS_TYPE_BOTTOM_LEVEL: u32 = 1;

pub const D3D12_ELEMENTS_LAYOUT_ARRAY: u32 = 0;
pub const D3D12_ELEMENTS_LAYOUT_ARRAY_OF_POINTERS: u32 = 1;

/// Vulkan bit `0x20` is `VK_BUILD_ACCELERATION_STRUCTURE_MOTION_BIT_NV`: mask it off (`& 0x1F`) and use MODE_UPDATE.
pub const D3D12_BUILD_FLAG_PERFORM_UPDATE: u32 = 0x20;

pub const D3D12_COPY_MODE_CLONE: u32 = 0;
pub const D3D12_COPY_MODE_COMPACT: u32 = 1;

pub const D3D12_POSTBUILD_COMPACTED_SIZE: u32 = 0;
pub const D3D12_POSTBUILD_TOOLS_VISUALIZATION: u32 = 1;
pub const D3D12_POSTBUILD_SERIALIZATION: u32 = 2;
pub const D3D12_POSTBUILD_CURRENT_SIZE: u32 = 3;

/// Rockstar formats: index 53 is a meshlet IB (stride bit 15 flips winding); vertex 16 is 24-24-16 quantized,
/// 8 bytes/vertex with a 32-byte `(bias.xyz, swizzle, scale.xyz)` header at `vb_va - 0x20`.
pub const ROCKSTAR_MESHLET_IFMT: u32 = 53;
pub const ROCKSTAR_QUANT24_VFMT: u32 = 16;
pub const MESHLET_FLIP_WINDING_BIT: u64 = 0x8000;

const MAX_GEOMETRIES_PER_BUILD: u32 = 1 << 16;
const MAX_POSTBUILD_DESCS: u32 = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnedGeometry {
    Triangles {
        flags: u32,
        transform3x4: u64,
        index_format: u32,
        vertex_format: u32,
        index_count: u32,
        vertex_count: u32,
        index_buffer: u64,
        vertex_buffer: u64,
        /// Raw stride from the title's descriptor (includes bit 15 when `index_format == 53`).
        vertex_stride: u64,
    },
    Aabbs {
        flags: u32,
        count: u64,
        start_address: u64,
        stride: u64,
    },
}

impl OwnedGeometry {
    /// True byte stride for vertex fetching (strips Rockstar meshlet bit 15 when `index_format == 53`).
    pub fn effective_vertex_stride(index_format: u32, raw_stride: u64) -> (u64, bool) {
        if index_format == ROCKSTAR_MESHLET_IFMT {
            let flip = (raw_stride & MESHLET_FLIP_WINDING_BIT) != 0;
            (raw_stride & !MESHLET_FLIP_WINDING_BIT, flip)
        } else {
            (raw_stride, false)
        }
    }

    pub fn from_raw(g: &XboxGeometryDesc) -> Option<Self> {
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (g as *const XboxGeometryDesc).cast::<u8>(),
                size_of::<XboxGeometryDesc>(),
            )
        };
        let u32_at = |off: usize| u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
        let u64_at = |off: usize| u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap());
        match g.kind {
            0 => Some(Self::Triangles {
                flags: g.flags,
                transform3x4: u64_at(0x08),
                index_format: u32_at(0x10),
                vertex_format: u32_at(0x14),
                index_count: u32_at(0x18),
                vertex_count: u32_at(0x1c),
                index_buffer: u64_at(0x20),
                vertex_buffer: u64_at(0x28),
                vertex_stride: u64_at(0x30),
            }),
            1 => Some(Self::Aabbs {
                flags: g.flags,
                count: u64_at(0x08),
                start_address: u64_at(0x10),
                stride: u64_at(0x18),
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedBuild {
    pub dest_va: u64,
    pub source_va: u64,
    pub scratch_va: u64,
    pub is_tlas: bool,
    pub is_rehydrate: bool,
    pub flags: u32,
    pub num_descs: u32,
    pub instance_descs_va: u64,
    pub geometries: Vec<OwnedGeometry>,
    pub postbuild: Vec<(u64, u32)>,
}

/// True when `[at, at + len)` may touch card-mapped title pages or overflows; `um::SPACE` also covers stacks and heaps.
fn touches_title_pages(at: u64, len: u64) -> bool {
    if at.checked_add(len).is_none() {
        return true;
    }
    let (Ok(at_usize), Ok(len_usize)) = (usize::try_from(at), usize::try_from(len)) else {
        return false;
    };
    crate::um::shown_page_counts(at_usize, len_usize).0 != 0
}

/// Under `d3d12x::guarded()` title pages are not read, so a CPU read never touches the VRAM aperture in a reset.
/// Other process memory is read with `pengvin_linux::mem::read`, which returns false instead of faulting.
fn safe_read_bytes(at: u64, out: &mut [u8]) -> bool {
    if at < 0x1_0000 || out.is_empty() || at.checked_add(out.len() as u64).is_none() {
        return false;
    }
    if crate::d3d12x::guarded() && touches_title_pages(at, out.len() as u64) {
        end_of_run(at);
    }
    match pengvin_linux::mem::read(at as usize, out) {
        Ok(()) => true,
        Err(why) => {
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(at = format_args!("{at:#x}"), len = out.len(), %why,
                    "host_rt: a caller struct is not readable, so it is read as absent (said once)");
            }
            false
        }
    }
}

fn end_of_run(at: u64) -> ! {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            "host_rt: title memory is guarded for the end of the run; a title thread asking host_rt to read it stops here"
        );
    }
    loop {
        std::thread::park();
    }
}

pub fn read_inputs(ptr: *const XboxBuildInputs) -> Option<XboxBuildInputs> {
    if ptr.is_null() {
        return None;
    }
    let mut inp = XboxBuildInputs::default();
    let bytes = unsafe {
        std::slice::from_raw_parts_mut((&raw mut inp).cast::<u8>(), size_of::<XboxBuildInputs>())
    };
    safe_read_bytes(ptr as u64, bytes).then_some(inp)
}

pub fn read_geometries(inputs: &XboxBuildInputs) -> Vec<OwnedGeometry> {
    if inputs.kind != D3D12_AS_TYPE_BOTTOM_LEVEL
        || inputs.num_descs == 0
        || inputs.num_descs > MAX_GEOMETRIES_PER_BUILD
        || inputs.descs == 0
    {
        return Vec::new();
    }
    let count = inputs.num_descs as usize;
    let mut raw = vec![XboxGeometryDesc::default(); count];
    let ok = match inputs.descs_layout {
        D3D12_ELEMENTS_LAYOUT_ARRAY => {
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(
                    raw.as_mut_ptr().cast::<u8>(),
                    count * size_of::<XboxGeometryDesc>(),
                )
            };
            safe_read_bytes(inputs.descs, bytes)
        }
        D3D12_ELEMENTS_LAYOUT_ARRAY_OF_POINTERS => {
            let mut ptrs = vec![0u64; count];
            let ptr_bytes = unsafe {
                std::slice::from_raw_parts_mut(ptrs.as_mut_ptr().cast::<u8>(), count * 8)
            };
            if !safe_read_bytes(inputs.descs, ptr_bytes) {
                false
            } else {
                ptrs.iter().zip(raw.iter_mut()).all(|(&p, dst)| {
                    let dst_bytes = unsafe {
                        std::slice::from_raw_parts_mut(
                            (dst as *mut XboxGeometryDesc).cast::<u8>(),
                            size_of::<XboxGeometryDesc>(),
                        )
                    };
                    safe_read_bytes(p, dst_bytes)
                })
            }
        }
        _ => false,
    };
    if !ok {
        return Vec::new();
    }
    raw.into_iter().filter_map(|g| OwnedGeometry::from_raw(&g)).collect()
}

pub fn read_postbuild(count: u32, ptr: *const XboxPostbuildDesc) -> Vec<(u64, u32)> {
    if count == 0 || ptr.is_null() || count > MAX_POSTBUILD_DESCS {
        return Vec::new();
    }
    let n = count as usize;
    let mut raw = vec![XboxPostbuildDesc::default(); n];
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(
            raw.as_mut_ptr().cast::<u8>(),
            n * size_of::<XboxPostbuildDesc>(),
        )
    };
    if !safe_read_bytes(ptr as u64, bytes) {
        return Vec::new();
    }
    raw.into_iter()
        .map(|p| (p.dest_buffer, p.info_type))
        .collect()
}

pub fn read_build_desc(
    desc_ptr: *const XboxBuildDesc,
    num_postbuild: u32,
    postbuild_ptr: *const XboxPostbuildDesc,
    is_rehydrate: bool,
) -> Option<OwnedBuild> {
    if desc_ptr.is_null() {
        return None;
    }
    let mut desc = XboxBuildDesc::default();
    let bytes = unsafe {
        std::slice::from_raw_parts_mut((&raw mut desc).cast::<u8>(), size_of::<XboxBuildDesc>())
    };
    if !safe_read_bytes(desc_ptr as u64, bytes) {
        return None;
    }
    let is_tlas = desc.inputs.kind == D3D12_AS_TYPE_TOP_LEVEL;
    let geometries = if is_tlas {
        Vec::new()
    } else {
        read_geometries(&desc.inputs)
    };
    let postbuild = read_postbuild(num_postbuild, postbuild_ptr);
    Some(OwnedBuild {
        dest_va: desc.dest_va,
        source_va: desc.source_va,
        scratch_va: desc.scratch_va,
        is_tlas,
        is_rehydrate,
        flags: desc.inputs.flags,
        num_descs: desc.inputs.num_descs,
        instance_descs_va: if is_tlas { desc.inputs.descs } else { 0 },
        geometries,
        postbuild,
    })
}

pub fn read_batched_desc2(ptr: *const XboxBatchedBuildDesc2) -> Option<OwnedBuild> {
    if ptr.is_null() {
        return None;
    }
    let mut raw = XboxBatchedBuildDesc2 {
        desc: XboxBuildDesc::default(),
        num_postbuild_info_descs: 0,
        _pad: 0,
        postbuild_info_descs: std::ptr::null(),
        stream_desc: [0; 2],
    };
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(
            (&raw mut raw).cast::<u8>(),
            size_of::<XboxBatchedBuildDesc2>(),
        )
    };
    if !safe_read_bytes(ptr as u64, bytes) {
        return None;
    }
    let is_tlas = raw.desc.inputs.kind == D3D12_AS_TYPE_TOP_LEVEL;
    let geometries = if is_tlas {
        Vec::new()
    } else {
        read_geometries(&raw.desc.inputs)
    };
    let postbuild = read_postbuild(raw.num_postbuild_info_descs, raw.postbuild_info_descs);
    Some(OwnedBuild {
        dest_va: raw.desc.dest_va,
        source_va: raw.desc.source_va,
        scratch_va: raw.desc.scratch_va,
        is_tlas,
        is_rehydrate: false,
        flags: raw.desc.inputs.flags,
        num_descs: raw.desc.inputs.num_descs,
        instance_descs_va: if is_tlas { raw.desc.inputs.descs } else { 0 },
        geometries,
        postbuild,
    })
}

/// Masks `& 0x1F` so PERFORM_UPDATE never leaks into the Vulkan motion bit; compaction is set identically at prebuild and build.
/// `ALLOW_DATA_ACCESS_KHR` on BLASes is required for `VK_KHR_ray_tracing_position_fetch`.
pub fn vk_build_flags(
    xbox_flags: u32,
    is_blas: bool,
    allow_data_access: bool,
) -> (VkFlags, bool) {
    let wants_update = (xbox_flags & D3D12_BUILD_FLAG_PERFORM_UPDATE) != 0;
    let mut f = xbox_flags & 0x1F;
    if (f & VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_TRACE_BIT_KHR) != 0
        && (f & VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_BUILD_BIT_KHR) != 0
    {
        f &= !VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_BUILD_BIT_KHR;
    }
    if is_blas && (f & VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_UPDATE_BIT_KHR) == 0 {
        f |= VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_COMPACTION_BIT_KHR;
    }
    if is_blas && allow_data_access {
        f |= VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_DATA_ACCESS_KHR;
    }
    (f, wants_update)
}

#[inline]
pub fn vk_geometry_flags(xbox_geom_flags: u32) -> VkFlags {
    xbox_geom_flags
        & (VK_GEOMETRY_OPAQUE_BIT_KHR | VK_GEOMETRY_NO_DUPLICATE_ANY_HIT_INVOCATION_BIT_KHR)
}

/// Rockstar `ROCKSTAR_QUANT24_VFMT (16)` is decoded on GPU to `VK_FORMAT_R32G32B32_SFLOAT`.
pub fn vk_vertex_format(dxgi_fmt: u32) -> Option<(VkFormat, u64)> {
    match dxgi_fmt {
        1 | 2 | 5 | 6 | ROCKSTAR_QUANT24_VFMT => Some((VK_FORMAT_R32G32B32_SFLOAT, 4)),
        15 => Some((VK_FORMAT_R32G32_SFLOAT, 4)),
        10 => Some((VK_FORMAT_R16G16B16A16_SFLOAT, 2)),
        11 => Some((VK_FORMAT_R16G16B16A16_UNORM, 2)),
        13 => Some((VK_FORMAT_R16G16B16A16_SNORM, 2)),
        24 => Some((VK_FORMAT_A2B10G10R10_UNORM_PACK32, 4)),
        28 => Some((VK_FORMAT_R8G8B8A8_UNORM, 1)),
        31 => Some((VK_FORMAT_R8G8B8A8_SNORM, 1)),
        34 => Some((VK_FORMAT_R16G16_SFLOAT, 2)),
        35 => Some((VK_FORMAT_R16G16_UNORM, 2)),
        37 => Some((VK_FORMAT_R16G16_SNORM, 2)),
        49 => Some((VK_FORMAT_R8G8_UNORM, 1)),
        51 => Some((VK_FORMAT_R8G8_SNORM, 1)),
        _ => None,
    }
}

pub fn vk_vertex_min_stride(fmt: VkFormat) -> u64 {
    match fmt {
        VK_FORMAT_R32G32B32_SFLOAT => 12,
        VK_FORMAT_R32G32_SFLOAT
        | VK_FORMAT_R16G16B16A16_SFLOAT
        | VK_FORMAT_R16G16B16A16_UNORM
        | VK_FORMAT_R16G16B16A16_SNORM => 8,
        VK_FORMAT_A2B10G10R10_UNORM_PACK32
        | VK_FORMAT_R8G8B8A8_UNORM
        | VK_FORMAT_R8G8B8A8_SNORM
        | VK_FORMAT_R16G16_SFLOAT
        | VK_FORMAT_R16G16_UNORM
        | VK_FORMAT_R16G16_SNORM => 4,
        VK_FORMAT_R8G8_UNORM | VK_FORMAT_R8G8_SNORM => 2,
        _ => 12,
    }
}

/// `ROCKSTAR_MESHLET_IFMT (53)` is decoded on GPU to `VK_INDEX_TYPE_UINT32`.
pub fn vk_index_type(dxgi_fmt: u32) -> u32 {
    match dxgi_fmt {
        0 => VK_INDEX_TYPE_NONE_KHR,
        39 | 42 | ROCKSTAR_MESHLET_IFMT => VK_INDEX_TYPE_UINT32,
        57 => VK_INDEX_TYPE_UINT16,
        _ => VK_INDEX_TYPE_NONE_KHR,
    }
}

pub fn triangle_primitive_count(index_format: u32, index_count: u32, vertex_count: u32) -> u32 {
    if index_format != 0 && index_count > 0 {
        index_count / 3
    } else {
        vertex_count / 3
    }
}

/// Murmur-style 64->32 hash; must match the GPU `RemapInstances` kernel bit for bit.
#[inline]
pub fn hash_u64(va: u64) -> u32 {
    let lo = va as u32;
    let hi = (va >> 32) as u32;
    let mut h = lo ^ hi.wrapping_mul(0x9e37_79b9);
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    h
}

/// Aligns sizes to D3D12X prebuild requirements: 256-byte AS alignment, `scratch_align` >= 256.
pub fn align_prebuild_sizes(
    result_bytes: u64,
    build_scratch_bytes: u64,
    update_scratch_bytes: u64,
    scratch_align: u64,
) -> XboxPrebuildInfo {
    let s_align = scratch_align.max(256);
    XboxPrebuildInfo {
        result_data_max_size: result_bytes.max(256).next_multiple_of(256),
        scratch_data_size: build_scratch_bytes.max(256).next_multiple_of(s_align),
        update_scratch_data_size: update_scratch_bytes.max(256).next_multiple_of(s_align),
    }
}

pub const REMAP_TABLE_MIN_CAP: u32 = 4096;
pub const REMAP_TABLE_MAX_CAP: u32 = 1 << 20;

pub fn remap_table_cap_for(blas_count: usize) -> u32 {
    let needed = blas_count.saturating_add(128).saturating_mul(2);
    needed
        .checked_next_power_of_two()
        .unwrap_or(REMAP_TABLE_MAX_CAP as usize)
        .clamp(REMAP_TABLE_MIN_CAP as usize, REMAP_TABLE_MAX_CAP as usize) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_flags_mask_perform_update_and_resolve_fast_trace_vs_build() {
        let (flags, update) =
            vk_build_flags(D3D12_BUILD_FLAG_PERFORM_UPDATE | 0x01, true, false);
        assert!(update);
        assert_eq!(flags, VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_UPDATE_BIT_KHR);
        assert_eq!(
            flags & 0x20,
            0,
            "PERFORM_UPDATE must not leak into Vulkan motion bit"
        );

        let (flags, update) = vk_build_flags(
            VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_TRACE_BIT_KHR
                | VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_BUILD_BIT_KHR,
            true,
            true,
        );
        assert!(!update);
        assert_eq!(
            flags,
            VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_TRACE_BIT_KHR
                | VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_COMPACTION_BIT_KHR
                | VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_DATA_ACCESS_KHR
        );

        let (tlas_flags, _) = vk_build_flags(
            VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_TRACE_BIT_KHR,
            false,
            true,
        );
        assert_eq!(
            tlas_flags,
            VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_TRACE_BIT_KHR
        );
    }

    #[test]
    fn meshlet_winding_bit_strips_from_stride_only_for_format_53() {
        assert_eq!(
            OwnedGeometry::effective_vertex_stride(ROCKSTAR_MESHLET_IFMT, 0x800c),
            (12, true)
        );
        assert_eq!(
            OwnedGeometry::effective_vertex_stride(ROCKSTAR_MESHLET_IFMT, 0x0008),
            (8, false)
        );
        assert_eq!(
            OwnedGeometry::effective_vertex_stride(57, 0x800c),
            (0x800c, false)
        );
    }

    #[test]
    fn formats_map_standard_and_rockstar_encodings() {
        assert_eq!(vk_vertex_format(6), Some((VK_FORMAT_R32G32B32_SFLOAT, 4)));
        assert_eq!(
            vk_vertex_format(ROCKSTAR_QUANT24_VFMT),
            Some((VK_FORMAT_R32G32B32_SFLOAT, 4))
        );
        assert_eq!(
            vk_vertex_format(10),
            Some((VK_FORMAT_R16G16B16A16_SFLOAT, 2))
        );
        assert_eq!(vk_vertex_format(999), None);

        assert_eq!(vk_index_type(0), VK_INDEX_TYPE_NONE_KHR);
        assert_eq!(vk_index_type(57), VK_INDEX_TYPE_UINT16);
        assert_eq!(vk_index_type(42), VK_INDEX_TYPE_UINT32);
        assert_eq!(vk_index_type(ROCKSTAR_MESHLET_IFMT), VK_INDEX_TYPE_UINT32);
    }

    #[test]
    fn read_geometries_handles_array_and_array_of_pointers() {
        let g0 = XboxGeometryDesc {
            kind: 0,
            flags: 1,
            data: [
                0x1111_0000,
                57u64 | (6u64 << 32),
                6u64 | (4u64 << 32),
                0x2222_0000,
                0x3333_0000,
                12,
            ],
        };

        let arr = [g0];
        let inputs_arr = XboxBuildInputs {
            kind: D3D12_AS_TYPE_BOTTOM_LEVEL,
            flags: 4,
            num_descs: 1,
            descs_layout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            descs: arr.as_ptr() as u64,
        };
        let parsed = read_geometries(&inputs_arr);
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed[0],
            OwnedGeometry::Triangles {
                flags: 1,
                transform3x4: 0x1111_0000,
                index_format: 57,
                vertex_format: 6,
                index_count: 6,
                vertex_count: 4,
                index_buffer: 0x2222_0000,
                vertex_buffer: 0x3333_0000,
                vertex_stride: 12,
            }
        );

        let ptrs = [(&raw const g0) as u64];
        let inputs_ptrs = XboxBuildInputs {
            descs_layout: D3D12_ELEMENTS_LAYOUT_ARRAY_OF_POINTERS,
            descs: ptrs.as_ptr() as u64,
            ..inputs_arr
        };
        assert_eq!(read_geometries(&inputs_ptrs), parsed);
    }

    #[test]
    fn read_inputs_of_stack_struct_succeeds_while_reads_are_guarded() {
        let _guarded = crate::d3d12x::guarded_for_test(true);
        assert!(crate::d3d12x::guarded());

        let stack_inputs = XboxBuildInputs {
            kind: D3D12_AS_TYPE_BOTTOM_LEVEL,
            flags: 0x4,
            num_descs: 3,
            descs_layout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            descs: 0x1234_5678,
        };
        let ptr = &raw const stack_inputs;
        assert!(
            !touches_title_pages(ptr as u64, size_of::<XboxBuildInputs>() as u64),
            "stack struct must not have shown um pages"
        );
        let got = read_inputs(ptr)
            .expect("stack XboxBuildInputs must read even when d3d12x::guarded is set");
        assert_eq!(got.kind, stack_inputs.kind);
        assert_eq!(got.flags, stack_inputs.flags);
        assert_eq!(got.num_descs, stack_inputs.num_descs);
        assert_eq!(got.descs_layout, stack_inputs.descs_layout);
        assert_eq!(got.descs, stack_inputs.descs);

        let wine_stack_like = 0x1dbf_e970u64;
        assert!(wine_stack_like >= crate::um::SPACE.0 as u64);
        assert!(wine_stack_like < crate::um::SPACE.1 as u64);
        assert!(
            !touches_title_pages(wine_stack_like, size_of::<XboxBuildInputs>() as u64),
            "non-shown address inside um::SPACE must not be refused"
        );

        assert!(touches_title_pages(u64::MAX - 4, 24));
        let mut buf = [0u8; 24];
        assert!(!safe_read_bytes(u64::MAX - 4, &mut buf));

        assert!(!safe_read_bytes(0, &mut buf));
        assert!(!safe_read_bytes(0x1000, &mut buf));
        assert!(!safe_read_bytes(0xffff, &mut buf));
    }

    #[test]
    fn a_caller_struct_on_a_page_that_cannot_be_read_is_refused_and_the_process_lives() {
        const PAGE: usize = 4096;
        // SAFETY: two fresh private pages of ours, the second with no access.
        let at = unsafe {
            let at = libc::mmap(
                std::ptr::null_mut(),
                2 * PAGE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(at, libc::MAP_FAILED);
            at.cast::<u8>().write_bytes(0x5a, PAGE);
            assert_eq!(libc::mprotect(at.cast::<u8>().add(PAGE).cast(), PAGE, libc::PROT_NONE), 0);
            at as u64
        };
        let mut inside = [0u8; 24];
        assert!(safe_read_bytes(at + PAGE as u64 - 24, &mut inside));
        assert_eq!(inside, [0x5a; 24]);
        let mut across = [0u8; 24];
        assert!(!safe_read_bytes(at + PAGE as u64 - 8, &mut across), "the struct ends on the page with no access");
        let mut beyond = [0u8; 24];
        assert!(!safe_read_bytes(at + PAGE as u64, &mut beyond));
        // SAFETY: the mapping made above.
        unsafe { libc::munmap(at as *mut libc::c_void, 2 * PAGE) };
    }
}
