//! Console-only flags (bits 24..31) are serialized as given: they decide where a stage finds its
//! root arguments (`d3d12x::root_layout`).

use std::ffi::c_void;
use std::sync::{Arc, OnceLock};

use crate::object::{
    self, E_INVALIDARG, E_NOINTERFACE, HRESULT, Iid, Object, ROOT_SIGNATURE, S_OK, Table, This,
    guid,
};
use crate::resource::PAGEABLE_IIDS;

const ROOT_SIGNATURE_IIDS: [Iid; 3] = [
    guid(
        0xc54a6b66,
        0x72df,
        0x4ee8,
        [0x8b, 0xe5, 0xa9, 0x46, 0xa1, 0x42, 0x92, 0x14],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// `ID3DBlob` / `ID3D10Blob` (`8ba5fb08-5195-40e2-ac58-0d989c3a0102`).
const BLOB_IID: Iid = guid(
    0x8ba5fb08,
    0x5195,
    0x40e2,
    [0xac, 0x58, 0x0d, 0x98, 0x9c, 0x3a, 0x01, 0x02],
);

/// `ID3D12RootSignatureDeserializer` (`34ab647b-3cc8-46ac-841b-c0965645c046`).
const DESERIALIZER_IID: Iid = guid(
    0x34ab647b,
    0x3cc8,
    0x46ac,
    [0x84, 0x1b, 0xc0, 0x96, 0x56, 0x45, 0xc0, 0x46],
);

/// `ID3D12VersionedRootSignatureDeserializer` (`7f91ce67-090c-4bb7-b78e-ed8ff2e31da0`).
const VERSIONED_DESERIALIZER_IID: Iid = guid(
    0x7f91ce67,
    0x090c,
    0x4bb7,
    [0xb7, 0x8e, 0xed, 0x8f, 0xf2, 0xe3, 0x1d, 0xa0],
);

const VERSION_1_0: u32 = 1;
const VERSION_1_1: u32 = 2;
const VERSION_1_2: u32 = 3;

const PARAM_DESCRIPTOR_TABLE: u32 = 0;
const PARAM_32BIT_CONSTANTS: u32 = 1;
const PARAM_CBV: u32 = 2;
const PARAM_SRV: u32 = 3;
const PARAM_UAV: u32 = 4;

const RANGE_SRV: u32 = 0;
const RANGE_UAV: u32 = 1;
const RANGE_CBV: u32 = 2;
const RANGE_SAMPLER: u32 = 3;

/// Default v1.1 flags implied by v1.0 descriptor ranges (`DESCRIPTORS_VOLATILE | DATA_VOLATILE`).
const V10_DEFAULT_RANGE_FLAGS: u32 = 0x1 | 0x2;
/// Default v1.1 flags implied by v1.0 root descriptors (`DATA_VOLATILE`).
const V10_DEFAULT_DESCRIPTOR_FLAGS: u32 = 0x2;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DescriptorRange {
    pub range_type: u32,
    pub num_descriptors: u32,
    pub base_shader_register: u32,
    pub register_space: u32,
    pub offset_in_descriptors_from_table_start: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DescriptorRange1 {
    pub range_type: u32,
    pub num_descriptors: u32,
    pub base_shader_register: u32,
    pub register_space: u32,
    pub flags: u32,
    pub offset_in_descriptors_from_table_start: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RootDescriptorTable {
    pub num_descriptor_ranges: u32,
    pub descriptor_ranges: *const DescriptorRange,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RootDescriptorTable1 {
    pub num_descriptor_ranges: u32,
    pub descriptor_ranges: *const DescriptorRange1,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootConstants {
    pub shader_register: u32,
    pub register_space: u32,
    pub num_32bit_values: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootDescriptor {
    pub shader_register: u32,
    pub register_space: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootDescriptor1 {
    pub shader_register: u32,
    pub register_space: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union RootParameterPayload {
    pub descriptor_table: RootDescriptorTable,
    pub constants: RootConstants,
    pub descriptor: RootDescriptor,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union RootParameter1Payload {
    pub descriptor_table: RootDescriptorTable1,
    pub constants: RootConstants,
    pub descriptor: RootDescriptor1,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RootParameter {
    pub parameter_type: u32,
    pub payload: RootParameterPayload,
    pub shader_visibility: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RootParameter1 {
    pub parameter_type: u32,
    pub payload: RootParameter1Payload,
    pub shader_visibility: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StaticSamplerDesc {
    pub filter: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub address_w: u32,
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison_func: u32,
    pub border_color: u32,
    pub min_lod: f32,
    pub max_lod: f32,
    pub shader_register: u32,
    pub register_space: u32,
    pub shader_visibility: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StaticSamplerDesc1 {
    pub filter: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub address_w: u32,
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison_func: u32,
    pub border_color: u32,
    pub min_lod: f32,
    pub max_lod: f32,
    pub shader_register: u32,
    pub register_space: u32,
    pub shader_visibility: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Desc {
    pub parameter_count: u32,
    pub parameters: *const c_void,
    pub sampler_count: u32,
    pub samplers: *const c_void,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VersionedDesc {
    version: u32,
    desc: Desc,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<DescriptorRange>() == 20);
    assert!(size_of::<DescriptorRange1>() == 24);
    assert!(size_of::<RootDescriptorTable>() == 16);
    assert!(size_of::<RootDescriptorTable1>() == 16);
    assert!(size_of::<RootConstants>() == 12);
    assert!(size_of::<RootDescriptor>() == 8);
    assert!(size_of::<RootDescriptor1>() == 12);
    assert!(size_of::<RootParameter>() == 32);
    assert!(std::mem::offset_of!(RootParameter, payload) == 8);
    assert!(std::mem::offset_of!(RootParameter, shader_visibility) == 24);
    assert!(size_of::<RootParameter1>() == 32);
    assert!(std::mem::offset_of!(RootParameter1, payload) == 8);
    assert!(std::mem::offset_of!(RootParameter1, shader_visibility) == 24);
    assert!(size_of::<StaticSamplerDesc>() == 52);
    assert!(size_of::<StaticSamplerDesc1>() == 56);
    assert!(size_of::<Desc>() == 40);
    assert!(size_of::<VersionedDesc>() == 48);
};

const fn version_supported(version: u32) -> bool {
    matches!(version, VERSION_1_0 | VERSION_1_1 | VERSION_1_2)
}

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
    14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15,
    21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

fn md5_compress(state: &mut [u32; 4], block: &[u8; 64]) {
    let mut m = [0u32; 16];
    for (i, w) in m.iter_mut().enumerate() {
        *w = u32::from_le_bytes(block[4 * i..4 * i + 4].try_into().expect("4 bytes"));
    }
    let [mut a, mut b, mut c, mut d] = *state;
    for i in 0..64 {
        let (f, g) = match i {
            0..=15 => ((b & c) | (!b & d), i),
            16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
            32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b | !d), (7 * i) % 16),
        };
        let next_b = b.wrapping_add(
            a.wrapping_add(f)
                .wrapping_add(MD5_K[i])
                .wrapping_add(m[g])
                .rotate_left(MD5_S[i]),
        );
        a = d;
        d = c;
        c = b;
        b = next_b;
    }
    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
}

fn dxbc_checksum(dxbc: &[u8]) -> [u8; 16] {
    debug_assert!(dxbc.len() > 20);
    let payload = &dxbc[20..];
    let length = payload.len();
    let num_bits = (length as u32).wrapping_mul(8);
    let num_bits2 = (num_bits >> 2) | 1;
    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];

    let leftover = length % 64;
    let full = length - leftover;
    for chunk in payload[..full].as_chunks::<64>().0 {
        md5_compress(&mut state, chunk);
    }

    let tail = &payload[full..];
    if leftover >= 56 {
        let mut b1 = [0u8; 64];
        b1[..leftover].copy_from_slice(tail);
        b1[leftover] = 0x80;
        md5_compress(&mut state, &b1);

        let mut b2 = [0u8; 64];
        b2[0..4].copy_from_slice(&num_bits.to_le_bytes());
        b2[60..64].copy_from_slice(&num_bits2.to_le_bytes());
        md5_compress(&mut state, &b2);
    } else {
        let mut b = [0u8; 64];
        b[0..4].copy_from_slice(&num_bits.to_le_bytes());
        b[4..4 + leftover].copy_from_slice(tail);
        b[4 + leftover] = 0x80;
        b[60..64].copy_from_slice(&num_bits2.to_le_bytes());
        md5_compress(&mut state, &b);
    }

    let mut out = [0u8; 16];
    for (i, w) in state.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn validate_range_types(types: impl Iterator<Item = u32>) -> Result<(), &'static str> {
    let mut have_view = false;
    let mut have_sampler = false;
    for rt in types {
        match rt {
            RANGE_SRV | RANGE_UAV | RANGE_CBV => have_view = true,
            RANGE_SAMPLER => have_sampler = true,
            _ => return Err("invalid descriptor range type"),
        }
    }
    if have_view && have_sampler {
        return Err("samplers cannot be mixed with CBVs/SRVs/UAVs in a descriptor table");
    }
    Ok(())
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn patch_u32(buf: &mut [u8], at: usize, v: u32) {
    buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

unsafe fn serialize_versioned_bytes(desc: &VersionedDesc) -> Result<Vec<u8>, &'static str> {
    let version = desc.version;
    if !version_supported(version) {
        return Err("unsupported root signature version");
    }
    let root = desc.desc;
    let param_count = root.parameter_count as usize;
    let sampler_count = root.sampler_count as usize;
    if param_count > 0 && root.parameters.is_null() {
        return Err("null root parameter array with non-zero count");
    }
    if sampler_count > 0 && root.samplers.is_null() {
        return Err("null static sampler array with non-zero count");
    }

    if version == VERSION_1_0 {
        let params = if param_count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(root.parameters.cast::<RootParameter>(), param_count) }
        };
        for p in params {
            match p.parameter_type {
                PARAM_DESCRIPTOR_TABLE => {
                    let t = unsafe { p.payload.descriptor_table };
                    let n = t.num_descriptor_ranges as usize;
                    if n > 0 && t.descriptor_ranges.is_null() {
                        return Err("null descriptor range array with non-zero count");
                    }
                    let ranges = if n == 0 {
                        &[]
                    } else {
                        unsafe { std::slice::from_raw_parts(t.descriptor_ranges, n) }
                    };
                    validate_range_types(ranges.iter().map(|r| r.range_type))?;
                }
                PARAM_32BIT_CONSTANTS | PARAM_CBV | PARAM_SRV | PARAM_UAV => {}
                _ => return Err("unknown root parameter type"),
            }
        }
    } else {
        let params = if param_count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(root.parameters.cast::<RootParameter1>(), param_count) }
        };
        for p in params {
            match p.parameter_type {
                PARAM_DESCRIPTOR_TABLE => {
                    let t = unsafe { p.payload.descriptor_table };
                    let n = t.num_descriptor_ranges as usize;
                    if n > 0 && t.descriptor_ranges.is_null() {
                        return Err("null descriptor range array with non-zero count");
                    }
                    let ranges = if n == 0 {
                        &[]
                    } else {
                        unsafe { std::slice::from_raw_parts(t.descriptor_ranges, n) }
                    };
                    validate_range_types(ranges.iter().map(|r| r.range_type))?;
                }
                PARAM_32BIT_CONSTANTS | PARAM_CBV | PARAM_SRV | PARAM_UAV => {}
                _ => return Err("unknown root parameter type"),
            }
        }
    }

    let mut out = Vec::with_capacity(128 + param_count * 32 + sampler_count * 56);

    out.extend_from_slice(b"DXBC");
    out.extend_from_slice(&[0u8; 16]); // checksum patched at end
    push_u32(&mut out, 1);
    let total_size_pos = out.len();
    push_u32(&mut out, 0); // total size patched at end
    push_u32(&mut out, 1);
    push_u32(&mut out, 0x24);

    out.extend_from_slice(b"RTS0");
    let chunk_size_pos = out.len();
    push_u32(&mut out, 0); // chunk size patched at end
    let chunk_start = out.len();

    push_u32(&mut out, version);
    push_u32(&mut out, root.parameter_count);
    push_u32(&mut out, 24); // parameters offset relative to chunk_start
    push_u32(&mut out, root.sampler_count);
    let samplers_off_pos = out.len();
    push_u32(&mut out, 0); // samplers offset patched below
    push_u32(&mut out, root.flags);

    let param_headers_pos = out.len();
    if version == VERSION_1_0 {
        let params = if param_count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(root.parameters.cast::<RootParameter>(), param_count) }
        };
        for p in params {
            push_u32(&mut out, p.parameter_type);
            push_u32(&mut out, p.shader_visibility);
            push_u32(&mut out, 0); // payload offset patched below
        }
        for (i, p) in params.iter().enumerate() {
            let rel = (out.len() - chunk_start) as u32;
            patch_u32(&mut out, param_headers_pos + 12 * i + 8, rel);
            match p.parameter_type {
                PARAM_DESCRIPTOR_TABLE => {
                    let t = unsafe { p.payload.descriptor_table };
                    let n = t.num_descriptor_ranges as usize;
                    push_u32(&mut out, t.num_descriptor_ranges);
                    let ranges_rel = (out.len() - chunk_start + 4) as u32;
                    push_u32(&mut out, ranges_rel);
                    let ranges = if n == 0 {
                        &[]
                    } else {
                        unsafe { std::slice::from_raw_parts(t.descriptor_ranges, n) }
                    };
                    for r in ranges {
                        push_u32(&mut out, r.range_type);
                        push_u32(&mut out, r.num_descriptors);
                        push_u32(&mut out, r.base_shader_register);
                        push_u32(&mut out, r.register_space);
                        push_u32(&mut out, r.offset_in_descriptors_from_table_start);
                    }
                }
                PARAM_32BIT_CONSTANTS => {
                    let c = unsafe { p.payload.constants };
                    push_u32(&mut out, c.shader_register);
                    push_u32(&mut out, c.register_space);
                    push_u32(&mut out, c.num_32bit_values);
                }
                PARAM_CBV | PARAM_SRV | PARAM_UAV => {
                    let d = unsafe { p.payload.descriptor };
                    push_u32(&mut out, d.shader_register);
                    push_u32(&mut out, d.register_space);
                }
                _ => unreachable!("validated above"),
            }
        }
    } else {
        let params = if param_count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(root.parameters.cast::<RootParameter1>(), param_count) }
        };
        for p in params {
            push_u32(&mut out, p.parameter_type);
            push_u32(&mut out, p.shader_visibility);
            push_u32(&mut out, 0); // payload offset patched below
        }
        for (i, p) in params.iter().enumerate() {
            let rel = (out.len() - chunk_start) as u32;
            patch_u32(&mut out, param_headers_pos + 12 * i + 8, rel);
            match p.parameter_type {
                PARAM_DESCRIPTOR_TABLE => {
                    let t = unsafe { p.payload.descriptor_table };
                    let n = t.num_descriptor_ranges as usize;
                    push_u32(&mut out, t.num_descriptor_ranges);
                    let ranges_rel = (out.len() - chunk_start + 4) as u32;
                    push_u32(&mut out, ranges_rel);
                    let ranges = if n == 0 {
                        &[]
                    } else {
                        unsafe { std::slice::from_raw_parts(t.descriptor_ranges, n) }
                    };
                    for r in ranges {
                        push_u32(&mut out, r.range_type);
                        push_u32(&mut out, r.num_descriptors);
                        push_u32(&mut out, r.base_shader_register);
                        push_u32(&mut out, r.register_space);
                        push_u32(&mut out, r.flags);
                        push_u32(&mut out, r.offset_in_descriptors_from_table_start);
                    }
                }
                PARAM_32BIT_CONSTANTS => {
                    let c = unsafe { p.payload.constants };
                    push_u32(&mut out, c.shader_register);
                    push_u32(&mut out, c.register_space);
                    push_u32(&mut out, c.num_32bit_values);
                }
                PARAM_CBV | PARAM_SRV | PARAM_UAV => {
                    let d = unsafe { p.payload.descriptor };
                    push_u32(&mut out, d.shader_register);
                    push_u32(&mut out, d.register_space);
                    push_u32(&mut out, d.flags);
                }
                _ => unreachable!("validated above"),
            }
        }
    }

    let samplers_rel = (out.len() - chunk_start) as u32;
    patch_u32(&mut out, samplers_off_pos, samplers_rel);
    if sampler_count > 0 {
        if version == VERSION_1_2 {
            let samplers = unsafe {
                std::slice::from_raw_parts(root.samplers.cast::<StaticSamplerDesc1>(), sampler_count)
            };
            for s in samplers {
                push_u32(&mut out, s.filter);
                push_u32(&mut out, s.address_u);
                push_u32(&mut out, s.address_v);
                push_u32(&mut out, s.address_w);
                push_u32(&mut out, s.mip_lod_bias.to_bits());
                push_u32(&mut out, s.max_anisotropy);
                push_u32(&mut out, s.comparison_func);
                push_u32(&mut out, s.border_color);
                push_u32(&mut out, s.min_lod.to_bits());
                push_u32(&mut out, s.max_lod.to_bits());
                push_u32(&mut out, s.shader_register);
                push_u32(&mut out, s.register_space);
                push_u32(&mut out, s.shader_visibility);
                push_u32(&mut out, s.flags);
            }
        } else {
            let samplers = unsafe {
                std::slice::from_raw_parts(root.samplers.cast::<StaticSamplerDesc>(), sampler_count)
            };
            for s in samplers {
                push_u32(&mut out, s.filter);
                push_u32(&mut out, s.address_u);
                push_u32(&mut out, s.address_v);
                push_u32(&mut out, s.address_w);
                push_u32(&mut out, s.mip_lod_bias.to_bits());
                push_u32(&mut out, s.max_anisotropy);
                push_u32(&mut out, s.comparison_func);
                push_u32(&mut out, s.border_color);
                push_u32(&mut out, s.min_lod.to_bits());
                push_u32(&mut out, s.max_lod.to_bits());
                push_u32(&mut out, s.shader_register);
                push_u32(&mut out, s.register_space);
                push_u32(&mut out, s.shader_visibility);
            }
        }
    }

    let total_size = out.len() as u32;
    let chunk_size = (out.len() - chunk_start) as u32;
    patch_u32(&mut out, total_size_pos, total_size);
    patch_u32(&mut out, chunk_size_pos, chunk_size);
    let checksum = dxbc_checksum(&out);
    out[4..20].copy_from_slice(&checksum);
    Ok(out)
}

#[derive(Clone)]
pub(crate) enum ParsedParam {
    Table(Vec<DescriptorRange1>),
    Constants(RootConstants),
    Descriptor { kind: u32, desc: RootDescriptor1 },
}

#[derive(Clone)]
pub(crate) struct ParsedParameter {
    visibility: u32,
    pub(crate) body: ParsedParam,
}

#[derive(Clone)]
pub(crate) struct ParsedRootSignature {
    version: u32,
    pub(crate) parameters: Vec<ParsedParameter>,
    pub(crate) samplers: Vec<StaticSamplerDesc1>,
    flags: u32,
}

fn read_u32(data: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    data.get(at..end)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn extract_rts0_strict(data: &[u8]) -> Option<&[u8]> {
    if data.len() < 32 || !data.starts_with(b"DXBC") {
        return None;
    }
    if read_u32(data, 20)? != 1 {
        return None;
    }
    let total = read_u32(data, 24)? as usize;
    if total < 32 || total > data.len() {
        return None;
    }
    let data = &data[..total];
    let chunks = read_u32(data, 28)? as usize;
    if chunks > 256 || 32usize.checked_add(chunks.checked_mul(4)?)? > total {
        return None;
    }
    for i in 0..chunks {
        let off = read_u32(data, 32 + 4 * i)? as usize;
        let tag = data.get(off..off + 4)?;
        let size = read_u32(data, off + 4)? as usize;
        let end = off.checked_add(8)?.checked_add(size)?;
        let body = data.get(off + 8..end)?;
        if tag == b"RTS0" {
            return Some(body);
        }
    }
    None
}

pub(crate) fn parse_dxbc_rts0(blob: &[u8]) -> Option<ParsedRootSignature> {
    let r = extract_rts0_strict(blob)?;
    if r.len() < 24 {
        return None;
    }
    let version = read_u32(r, 0)?;
    if !version_supported(version) {
        return None;
    }
    let param_count = read_u32(r, 4)? as usize;
    let param_off = read_u32(r, 8)? as usize;
    let sampler_count = read_u32(r, 12)? as usize;
    let sampler_off = read_u32(r, 16)? as usize;
    let flags = read_u32(r, 20)?;

    if param_count > 0 && param_off.checked_add(param_count.checked_mul(12)?)? > r.len() {
        return None;
    }
    let mut parameters = Vec::with_capacity(param_count);
    for i in 0..param_count {
        let base = param_off + 12 * i;
        let kind = read_u32(r, base)?;
        let visibility = read_u32(r, base + 4)?;
        let data_off = read_u32(r, base + 8)? as usize;
        let body = match kind {
            PARAM_DESCRIPTOR_TABLE => {
                let range_count = read_u32(r, data_off)? as usize;
                let range_off = read_u32(r, data_off + 4)? as usize;
                let stride = if version == VERSION_1_0 { 20 } else { 24 };
                if range_count > 0
                    && range_off.checked_add(range_count.checked_mul(stride)?)? > r.len()
                {
                    return None;
                }
                let mut ranges = Vec::with_capacity(range_count);
                for j in 0..range_count {
                    let at = range_off + stride * j;
                    let range_type = read_u32(r, at)?;
                    if range_type > RANGE_SAMPLER {
                        return None;
                    }
                    let num_descriptors = read_u32(r, at + 4)?;
                    let base_shader_register = read_u32(r, at + 8)?;
                    let register_space = read_u32(r, at + 12)?;
                    let (range_flags, offset_in_descriptors_from_table_start) =
                        if version == VERSION_1_0 {
                            (V10_DEFAULT_RANGE_FLAGS, read_u32(r, at + 16)?)
                        } else {
                            (read_u32(r, at + 16)?, read_u32(r, at + 20)?)
                        };
                    ranges.push(DescriptorRange1 {
                        range_type,
                        num_descriptors,
                        base_shader_register,
                        register_space,
                        flags: range_flags,
                        offset_in_descriptors_from_table_start,
                    });
                }
                ParsedParam::Table(ranges)
            }
            PARAM_32BIT_CONSTANTS => ParsedParam::Constants(RootConstants {
                shader_register: read_u32(r, data_off)?,
                register_space: read_u32(r, data_off + 4)?,
                num_32bit_values: read_u32(r, data_off + 8)?,
            }),
            PARAM_CBV | PARAM_SRV | PARAM_UAV => {
                let shader_register = read_u32(r, data_off)?;
                let register_space = read_u32(r, data_off + 4)?;
                let desc_flags = if version == VERSION_1_0 {
                    V10_DEFAULT_DESCRIPTOR_FLAGS
                } else {
                    read_u32(r, data_off + 8)?
                };
                ParsedParam::Descriptor {
                    kind,
                    desc: RootDescriptor1 {
                        shader_register,
                        register_space,
                        flags: desc_flags,
                    },
                }
            }
            _ => return None,
        };
        parameters.push(ParsedParameter { visibility, body });
    }

    let sampler_stride = if version == VERSION_1_2 { 56 } else { 52 };
    if sampler_count > 0
        && sampler_off.checked_add(sampler_count.checked_mul(sampler_stride)?)? > r.len()
    {
        return None;
    }
    let mut samplers = Vec::with_capacity(sampler_count);
    for i in 0..sampler_count {
        let at = sampler_off + sampler_stride * i;
        samplers.push(StaticSamplerDesc1 {
            filter: read_u32(r, at)?,
            address_u: read_u32(r, at + 4)?,
            address_v: read_u32(r, at + 8)?,
            address_w: read_u32(r, at + 12)?,
            mip_lod_bias: f32::from_bits(read_u32(r, at + 16)?),
            max_anisotropy: read_u32(r, at + 20)?,
            comparison_func: read_u32(r, at + 24)?,
            border_color: read_u32(r, at + 28)?,
            min_lod: f32::from_bits(read_u32(r, at + 32)?),
            max_lod: f32::from_bits(read_u32(r, at + 36)?),
            shader_register: read_u32(r, at + 40)?,
            register_space: read_u32(r, at + 44)?,
            shader_visibility: read_u32(r, at + 48)?,
            flags: if version == VERSION_1_2 {
                read_u32(r, at + 52)?
            } else {
                0
            },
        });
    }

    Some(ParsedRootSignature {
        version,
        parameters,
        samplers,
        flags,
    })
}

enum OwnedParams {
    V10 {
        _ranges: Vec<Box<[DescriptorRange]>>,
        _params: Box<[RootParameter]>,
    },
    V11 {
        _ranges: Vec<Box<[DescriptorRange1]>>,
        _params: Box<[RootParameter1]>,
    },
}

enum OwnedSamplers {
    V10 { _samplers: Box<[StaticSamplerDesc]> },
    V12 { _samplers: Box<[StaticSamplerDesc1]> },
}

struct OwnedVersionedDesc {
    desc: VersionedDesc,
    _params: OwnedParams,
    _samplers: OwnedSamplers,
}

// SAFETY: immutable once constructed; owns all pointed-to heap slices for its entire lifetime.
unsafe impl Send for OwnedVersionedDesc {}
unsafe impl Sync for OwnedVersionedDesc {}

impl ParsedRootSignature {
    fn materialize(&self, target_version: u32) -> OwnedVersionedDesc {
        let (owned_params, params_ptr) = if target_version == VERSION_1_0 {
            let mut ranges_owner: Vec<Box<[DescriptorRange]>> = Vec::new();
            let mut params = Vec::with_capacity(self.parameters.len());
            for p in &self.parameters {
                let (parameter_type, payload) = match &p.body {
                    ParsedParam::Table(rs) => {
                        let boxed: Box<[DescriptorRange]> = rs
                            .iter()
                            .map(|r| DescriptorRange {
                                range_type: r.range_type,
                                num_descriptors: r.num_descriptors,
                                base_shader_register: r.base_shader_register,
                                register_space: r.register_space,
                                offset_in_descriptors_from_table_start:
                                    r.offset_in_descriptors_from_table_start,
                            })
                            .collect();
                        let ptr = if boxed.is_empty() {
                            std::ptr::null()
                        } else {
                            boxed.as_ptr()
                        };
                        let count = boxed.len() as u32;
                        ranges_owner.push(boxed);
                        (
                            PARAM_DESCRIPTOR_TABLE,
                            RootParameterPayload {
                                descriptor_table: RootDescriptorTable {
                                    num_descriptor_ranges: count,
                                    descriptor_ranges: ptr,
                                },
                            },
                        )
                    }
                    ParsedParam::Constants(c) => (
                        PARAM_32BIT_CONSTANTS,
                        RootParameterPayload { constants: *c },
                    ),
                    ParsedParam::Descriptor { kind, desc } => (
                        *kind,
                        RootParameterPayload {
                            descriptor: RootDescriptor {
                                shader_register: desc.shader_register,
                                register_space: desc.register_space,
                            },
                        },
                    ),
                };
                params.push(RootParameter {
                    parameter_type,
                    payload,
                    shader_visibility: p.visibility,
                });
            }
            let boxed: Box<[RootParameter]> = params.into_boxed_slice();
            let ptr = if boxed.is_empty() {
                std::ptr::null()
            } else {
                boxed.as_ptr().cast::<c_void>()
            };
            (
                OwnedParams::V10 {
                    _ranges: ranges_owner,
                    _params: boxed,
                },
                ptr,
            )
        } else {
            let mut ranges_owner: Vec<Box<[DescriptorRange1]>> = Vec::new();
            let mut params = Vec::with_capacity(self.parameters.len());
            for p in &self.parameters {
                let (parameter_type, payload) = match &p.body {
                    ParsedParam::Table(rs) => {
                        let boxed: Box<[DescriptorRange1]> = rs.clone().into_boxed_slice();
                        let ptr = if boxed.is_empty() {
                            std::ptr::null()
                        } else {
                            boxed.as_ptr()
                        };
                        let count = boxed.len() as u32;
                        ranges_owner.push(boxed);
                        (
                            PARAM_DESCRIPTOR_TABLE,
                            RootParameter1Payload {
                                descriptor_table: RootDescriptorTable1 {
                                    num_descriptor_ranges: count,
                                    descriptor_ranges: ptr,
                                },
                            },
                        )
                    }
                    ParsedParam::Constants(c) => (
                        PARAM_32BIT_CONSTANTS,
                        RootParameter1Payload { constants: *c },
                    ),
                    ParsedParam::Descriptor { kind, desc } => (
                        *kind,
                        RootParameter1Payload { descriptor: *desc },
                    ),
                };
                params.push(RootParameter1 {
                    parameter_type,
                    payload,
                    shader_visibility: p.visibility,
                });
            }
            let boxed: Box<[RootParameter1]> = params.into_boxed_slice();
            let ptr = if boxed.is_empty() {
                std::ptr::null()
            } else {
                boxed.as_ptr().cast::<c_void>()
            };
            (
                OwnedParams::V11 {
                    _ranges: ranges_owner,
                    _params: boxed,
                },
                ptr,
            )
        };

        let (owned_samplers, samplers_ptr) = if target_version == VERSION_1_2 {
            let boxed: Box<[StaticSamplerDesc1]> = self.samplers.clone().into_boxed_slice();
            let ptr = if boxed.is_empty() {
                std::ptr::null()
            } else {
                boxed.as_ptr().cast::<c_void>()
            };
            (OwnedSamplers::V12 { _samplers: boxed }, ptr)
        } else {
            let boxed: Box<[StaticSamplerDesc]> = self
                .samplers
                .iter()
                .map(|s| StaticSamplerDesc {
                    filter: s.filter,
                    address_u: s.address_u,
                    address_v: s.address_v,
                    address_w: s.address_w,
                    mip_lod_bias: s.mip_lod_bias,
                    max_anisotropy: s.max_anisotropy,
                    comparison_func: s.comparison_func,
                    border_color: s.border_color,
                    min_lod: s.min_lod,
                    max_lod: s.max_lod,
                    shader_register: s.shader_register,
                    register_space: s.register_space,
                    shader_visibility: s.shader_visibility,
                })
                .collect();
            let ptr = if boxed.is_empty() {
                std::ptr::null()
            } else {
                boxed.as_ptr().cast::<c_void>()
            };
            (OwnedSamplers::V10 { _samplers: boxed }, ptr)
        };

        OwnedVersionedDesc {
            desc: VersionedDesc {
                version: target_version,
                desc: Desc {
                    parameter_count: self.parameters.len() as u32,
                    parameters: params_ptr,
                    sampler_count: self.samplers.len() as u32,
                    samplers: samplers_ptr,
                    flags: self.flags,
                },
            },
            _params: owned_params,
            _samplers: owned_samplers,
        }
    }
}

#[repr(C)]
struct Blob {
    object: Object,
    data: Box<[u8]>,
}

fn new_blob(bytes: Vec<u8>) -> *mut c_void {
    let blob = Box::new(Blob {
        object: Object::new(&BLOB_FUNCTIONS),
        data: bytes.into_boxed_slice(),
    });
    let raw = Box::into_raw(blob);
    object::add_ref(raw.cast());
    raw.cast()
}

extern "win64" fn blob_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &[BLOB_IID]).then_some(this);
    object::answer(ROOT_SIGNATURE, iid, found, out)
}

extern "win64" fn blob_release(this: This) -> u32 {
    object::release_boxed::<Blob>(this)
}

extern "win64" fn blob_buffer_pointer(this: This) -> *mut c_void {
    let blob = unsafe { &*this.cast::<Blob>() };
    blob.data.as_ptr().cast_mut().cast()
}

extern "win64" fn blob_buffer_size(this: This) -> usize {
    let blob = unsafe { &*this.cast::<Blob>() };
    blob.data.len()
}

pub(crate) static BLOB_FUNCTIONS: Table<8> = {
    let mut f = object::missing_table::<ROOT_SIGNATURE, 8>();
    f[0] = blob_query as *const ();
    f[2] = blob_release as *const ();
    f[3] = blob_buffer_pointer as *const (); // 0x18
    f[4] = blob_buffer_size as *const (); // 0x20
    Table(f)
};

#[repr(C)]
struct Deserializer {
    object: Object,
    owned: OwnedVersionedDesc,
}

extern "win64" fn deserializer_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &[DESERIALIZER_IID]).then_some(this);
    object::answer(ROOT_SIGNATURE, iid, found, out)
}

extern "win64" fn deserializer_release(this: This) -> u32 {
    object::release_boxed::<Deserializer>(this)
}

extern "win64" fn deserializer_get_desc(this: This) -> *const Desc {
    let d = unsafe { &*this.cast::<Deserializer>() };
    &raw const d.owned.desc.desc
}

pub(crate) static DESERIALIZER_FUNCTIONS: Table<8> = {
    let mut f = object::missing_table::<ROOT_SIGNATURE, 8>();
    f[0] = deserializer_query as *const ();
    f[2] = deserializer_release as *const ();
    f[3] = deserializer_get_desc as *const (); // 0x18
    Table(f)
};

#[repr(C)]
struct VersionedDeserializer {
    object: Object,
    parsed: ParsedRootSignature,
    unconverted: OwnedVersionedDesc,
    converted: [OnceLock<Box<OwnedVersionedDesc>>; 3],
}

extern "win64" fn versioned_deserializer_query(
    this: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let found = object::is(iid, &[VERSIONED_DESERIALIZER_IID]).then_some(this);
    object::answer(ROOT_SIGNATURE, iid, found, out)
}

extern "win64" fn versioned_deserializer_release(this: This) -> u32 {
    object::release_boxed::<VersionedDeserializer>(this)
}

extern "win64" fn versioned_deserializer_get_desc_at_version(
    this: This,
    version: u32,
    out: *mut *const VersionedDesc,
) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(std::ptr::null()) };
    if !version_supported(version) {
        return E_INVALIDARG;
    }
    let d = unsafe { &*this.cast::<VersionedDeserializer>() };
    if version == d.unconverted.desc.version {
        unsafe { out.write(&raw const d.unconverted.desc) };
        return S_OK;
    }
    let slot = &d.converted[(version - 1) as usize];
    let owned = slot.get_or_init(|| Box::new(d.parsed.materialize(version)));
    unsafe { out.write(&raw const owned.desc) };
    S_OK
}

extern "win64" fn versioned_deserializer_get_unconverted_desc(this: This) -> *const VersionedDesc {
    let d = unsafe { &*this.cast::<VersionedDeserializer>() };
    &raw const d.unconverted.desc
}

pub(crate) static VERSIONED_DESERIALIZER_FUNCTIONS: Table<8> = {
    let mut f = object::missing_table::<ROOT_SIGNATURE, 8>();
    f[0] = versioned_deserializer_query as *const ();
    f[2] = versioned_deserializer_release as *const ();
    f[3] = versioned_deserializer_get_desc_at_version as *const (); // 0x18
    f[4] = versioned_deserializer_get_unconverted_desc as *const (); // 0x20
    Table(f)
};

fn write_error_blob(error: *mut *mut c_void, message: &str) {
    if !error.is_null() {
        let mut bytes = message.as_bytes().to_vec();
        bytes.push(0);
        unsafe { error.write(new_blob(bytes)) };
    }
}

/// # Safety
///
/// `desc` is null or a readable [`Desc`] whose parameter and sampler arrays, and every range
/// array they name, hold the counts it states. `blob` and `error` are each null or valid to write
/// a pointer.
/// Each parameter's `payload` must have the initialized union variant selected by `param_type`.
pub unsafe extern "win64" fn serialize(
    desc: *const Desc,
    version: u32,
    blob: *mut *mut c_void,
    error: *mut *mut c_void,
) -> HRESULT {
    if !error.is_null() {
        unsafe { error.write(std::ptr::null_mut()) };
    }
    if !blob.is_null() {
        unsafe { blob.write(std::ptr::null_mut()) };
    }
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if blob.is_null() || version != VERSION_1_0 {
        return E_INVALIDARG;
    }
    let versioned = VersionedDesc {
        version: VERSION_1_0,
        desc,
    };
    match unsafe { serialize_versioned_bytes(&versioned) } {
        Ok(bytes) => {
            unsafe { blob.write(new_blob(bytes)) };
            S_OK
        }
        Err(why) => {
            tracing::warn!(why, "D3D12SerializeRootSignature failed");
            write_error_blob(error, why);
            E_INVALIDARG
        }
    }
}

/// # Safety
///
/// `desc` is null or a readable [`VersionedDesc`] whose arrays, of the layout its version
/// names, hold the counts it states. `blob` and `error` are each null or valid to write a pointer.
/// Each parameter's `payload` must have the initialized union variant selected by `param_type`.
pub unsafe extern "win64" fn serialize_versioned(
    desc: *const VersionedDesc,
    blob: *mut *mut c_void,
    error: *mut *mut c_void,
) -> HRESULT {
    if !error.is_null() {
        unsafe { error.write(std::ptr::null_mut()) };
    }
    if !blob.is_null() {
        unsafe { blob.write(std::ptr::null_mut()) };
    }
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if blob.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { serialize_versioned_bytes(&desc) } {
        Ok(bytes) => {
            unsafe { blob.write(new_blob(bytes)) };
            S_OK
        }
        Err(why) => {
            tracing::warn!(why, version = desc.version, "D3D12SerializeVersionedRootSignature failed");
            write_error_blob(error, why);
            E_INVALIDARG
        }
    }
}

/// # Safety
///
/// `blob` is null or valid to read `size` bytes; `iid` is null or readable; `out` is null or
/// valid to write a pointer.
pub unsafe extern "win64" fn create_deserializer(
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: *mut *mut c_void,
) -> HRESULT {
    if !out.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
    }
    if blob.is_null() || size == 0 || iid.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    let bytes = unsafe { std::slice::from_raw_parts(blob, size) };
    let Some(parsed) = parse_dxbc_rts0(bytes) else {
        return E_INVALIDARG;
    };
    let wanted = unsafe { *iid };
    if wanted == DESERIALIZER_IID || wanted == object::IUNKNOWN {
        let owned = parsed.materialize(VERSION_1_0);
        let obj = Box::new(Deserializer {
            object: Object::new(&DESERIALIZER_FUNCTIONS),
            owned,
        });
        let raw = Box::into_raw(obj);
        object::add_ref(raw.cast());
        unsafe { out.write(raw.cast()) };
        return S_OK;
    }
    if wanted == VERSIONED_DESERIALIZER_IID {
        let unconverted = parsed.materialize(parsed.version);
        let obj = Box::new(VersionedDeserializer {
            object: Object::new(&VERSIONED_DESERIALIZER_FUNCTIONS),
            parsed,
            unconverted,
            converted: [const { OnceLock::new() }; 3],
        });
        let raw = Box::into_raw(obj);
        object::add_ref(raw.cast());
        unsafe { out.write(raw.cast()) };
        return S_OK;
    }
    E_NOINTERFACE
}

/// # Safety
///
/// `blob` is null or valid to read `size` bytes; `iid` is null or readable; `out` is null or
/// valid to write a pointer.
pub unsafe extern "win64" fn create_versioned_deserializer(
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: *mut *mut c_void,
) -> HRESULT {
    if !out.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
    }
    if blob.is_null() || size == 0 || iid.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    let bytes = unsafe { std::slice::from_raw_parts(blob, size) };
    let Some(parsed) = parse_dxbc_rts0(bytes) else {
        return E_INVALIDARG;
    };
    let wanted = unsafe { *iid };
    if wanted == VERSIONED_DESERIALIZER_IID || wanted == object::IUNKNOWN {
        let unconverted = parsed.materialize(parsed.version);
        let obj = Box::new(VersionedDeserializer {
            object: Object::new(&VERSIONED_DESERIALIZER_FUNCTIONS),
            parsed,
            unconverted,
            converted: [const { OnceLock::new() }; 3],
        });
        let raw = Box::into_raw(obj);
        object::add_ref(raw.cast());
        unsafe { out.write(raw.cast()) };
        return S_OK;
    }
    E_NOINTERFACE
}

#[repr(C)]
struct RootSignature {
    object: Object,
    blob: Vec<u8>,
    flags: u32,
    graphics_layout: OnceLock<Option<Arc<crate::d3d12x::RootLayout>>>,
    compute_layout: OnceLock<Option<Arc<crate::d3d12x::RootLayout>>>,
}

pub(crate) fn blob<'a>(this: This) -> Option<&'a [u8]> {
    if this.is_null() {
        return None;
    }
    let root = unsafe { &*(this as *const RootSignature) };
    Some(&root.blob)
}

pub(crate) fn cached_layout(
    this: This,
    compute: bool,
) -> (Option<Arc<crate::d3d12x::RootLayout>>, u32) {
    if this.is_null() {
        return (None, 0);
    }
    let root = unsafe { &*(this as *const RootSignature) };
    let slot = if compute {
        &root.compute_layout
    } else {
        &root.graphics_layout
    };
    let layout = slot
        .get_or_init(|| {
            rts0(&root.blob)
                .and_then(|r| crate::d3d12x::root_layout(r, compute))
                .map(Arc::new)
        })
        .clone();
    (layout, root.flags)
}

pub(crate) fn rts0(blob: &[u8]) -> Option<&[u8]> {
    let u32_at = |b: &[u8], at: usize| {
        b.get(at..at + 4)
            .map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
    };
    if !blob.starts_with(b"DXBC") {
        return Some(blob);
    }
    let parts = u32_at(blob, 28)? as usize;
    for k in 0..parts.min(64) {
        let off = u32_at(blob, 32 + 4 * k)? as usize;
        if blob.get(off..off + 4) == Some(b"RTS0") {
            let size = u32_at(blob, off + 4)? as usize;
            return blob.get(off + 8..off + 8 + size);
        }
    }
    None
}

pub(crate) fn blob_flags(blob: &[u8]) -> Option<(u32, u32)> {
    let r = rts0(blob)?;
    let u32_at = |at: usize| {
        r.get(at..at + 4)
            .map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
    };
    Some((u32_at(20)?, u32_at(4)?))
}

pub(crate) extern "win64" fn create(
    _: This,
    _nodes: u32,
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if blob.is_null() || size == 0 {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes `size` bytes.
    let blob = unsafe { std::slice::from_raw_parts(blob, size) }.to_vec();
    let flags = blob_flags(&blob).map_or(0, |(f, _)| f);
    tracing::debug!(size, flags = ?blob_flags(&blob).map(|(f, _)| format!("{f:#x}")), "root signature");
    let root = Box::new(RootSignature {
        object: Object::new(&FUNCTIONS),
        blob,
        flags,
        graphics_layout: OnceLock::new(),
        compute_layout: OnceLock::new(),
    });
    object::hand_out(ROOT_SIGNATURE, root, iid, &ROOT_SIGNATURE_IIDS, out)
}

extern "win64" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &ROOT_SIGNATURE_IIDS).then_some(this);
    object::answer(ROOT_SIGNATURE, iid, found, out)
}
extern "win64" fn release(this: This) -> u32 {
    object::release_boxed::<RootSignature>(this)
}

/// IUnknown 3, object 4, device child 1.
pub(crate) static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<ROOT_SIGNATURE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;

    const OTHER_IID: Iid = guid(0x5a5a_5a5a, 0x5a5a, 0x5a5a, [0x5a; 8]);

    fn blob_slice<'a>(blob: This) -> &'a [u8] {
        let data = slot::<extern "win64" fn(This) -> *const u8>(blob, 0x18)(blob);
        let size = slot::<extern "win64" fn(This) -> usize>(blob, 0x20)(blob);
        assert!(!data.is_null() && size > 0);
        unsafe { std::slice::from_raw_parts(data, size) }
    }

    fn release_com(obj: This) -> u32 {
        slot::<extern "win64" fn(This) -> u32>(obj, 0x10)(obj)
    }

    /// The host's structures, field for field (64-bit layout).
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn descriptions_keep_the_pc_layout() {
        assert_eq!(std::mem::size_of::<Desc>(), 40);
        assert_eq!(std::mem::offset_of!(Desc, parameter_count), 0);
        assert_eq!(std::mem::offset_of!(Desc, parameters), 8);
        assert_eq!(std::mem::offset_of!(Desc, sampler_count), 16);
        assert_eq!(std::mem::offset_of!(Desc, samplers), 24);
        assert_eq!(std::mem::offset_of!(Desc, flags), 32);
        assert_eq!(std::mem::size_of::<VersionedDesc>(), 48);
        assert_eq!(std::mem::offset_of!(VersionedDesc, version), 0);
        assert_eq!(std::mem::offset_of!(VersionedDesc, desc), 8);
    }

    #[test]
    fn v1_0_serialize_deserialize_and_root_layout_round_trip() {
        let ranges = [
            DescriptorRange {
                range_type: RANGE_SRV,
                num_descriptors: 4,
                base_shader_register: 0,
                register_space: 0,
                offset_in_descriptors_from_table_start: 0,
            },
            DescriptorRange {
                range_type: RANGE_UAV,
                num_descriptors: 2,
                base_shader_register: 1,
                register_space: 3,
                offset_in_descriptors_from_table_start: u32::MAX,
            },
        ];
        let params = [
            RootParameter {
                parameter_type: PARAM_DESCRIPTOR_TABLE,
                payload: RootParameterPayload {
                    descriptor_table: RootDescriptorTable {
                        num_descriptor_ranges: ranges.len() as u32,
                        descriptor_ranges: ranges.as_ptr(),
                    },
                },
                shader_visibility: 5,
            },
            RootParameter {
                parameter_type: PARAM_32BIT_CONSTANTS,
                payload: RootParameterPayload {
                    constants: RootConstants {
                        shader_register: 2,
                        register_space: 1,
                        num_32bit_values: 4,
                    },
                },
                shader_visibility: 0,
            },
            RootParameter {
                parameter_type: PARAM_CBV,
                payload: RootParameterPayload {
                    descriptor: RootDescriptor {
                        shader_register: 0,
                        register_space: 0,
                    },
                },
                shader_visibility: 1,
            },
            RootParameter {
                parameter_type: PARAM_SRV,
                payload: RootParameterPayload {
                    descriptor: RootDescriptor {
                        shader_register: 5,
                        register_space: 2,
                    },
                },
                shader_visibility: 0,
            },
            RootParameter {
                parameter_type: PARAM_UAV,
                payload: RootParameterPayload {
                    descriptor: RootDescriptor {
                        shader_register: 7,
                        register_space: 4,
                    },
                },
                shader_visibility: 0,
            },
        ];
        let samplers = [StaticSamplerDesc {
            filter: 0x15,
            address_u: 1,
            address_v: 2,
            address_w: 3,
            mip_lod_bias: -0.5,
            max_anisotropy: 8,
            comparison_func: 4,
            border_color: 2,
            min_lod: 0.0,
            max_lod: 13.0,
            shader_register: 3,
            register_space: 1,
            shader_visibility: 5,
        }];
        let desc = Desc {
            parameter_count: params.len() as u32,
            parameters: params.as_ptr().cast(),
            sampler_count: samplers.len() as u32,
            samplers: samplers.as_ptr().cast(),
            flags: 0x0100_0c01,
        };
        let (mut blob_ptr, mut err) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: local inputs and out slots, with the lengths they state.
        assert_eq!(unsafe { serialize(&desc, VERSION_1_0, &mut blob_ptr, &mut err) }, S_OK);
        assert!(err.is_null());
        let blob_obj = blob_ptr.cast_const().cast::<Object>();

        let qi = slot::<extern "win64" fn(This, *const Iid, *mut This) -> HRESULT>(blob_obj, 0);
        let mut queried = std::ptr::null();
        assert_eq!(qi(blob_obj, &BLOB_IID, &mut queried), S_OK);
        assert!(std::ptr::eq(queried, blob_obj));
        assert_eq!(release_com(queried), 1);
        assert_eq!(qi(blob_obj, &OTHER_IID, &mut queried), E_NOINTERFACE);
        assert!(queried.is_null());

        let bytes = blob_slice(blob_obj);
        let parsed_dxbc = pengvin_shader::Container::parse(bytes).unwrap();
        assert!(parsed_dxbc.part(pengvin_shader::FourCC(*b"RTS0")).is_some());

        assert_eq!(blob_flags(bytes), Some((0x0100_0c01, 5)));
        let rts = rts0(bytes).unwrap();
        let layout = crate::d3d12x::root_layout(rts, true).unwrap();
        assert_eq!(layout.params.len(), 5);
        assert!(layout.memory);
        assert_eq!(layout.end, crate::d3d12x::COMPUTE_USER_LIMIT);
        assert_eq!(layout.spill_dwords, 11);
        assert_eq!(layout.params[0].location, crate::d3d12x::RootLocation::Spill(0));
        assert_eq!(layout.params[4].location, crate::d3d12x::RootLocation::Spill(9));

        let mut root_obj = std::ptr::null();
        assert_eq!(
            create(
                std::ptr::null(),
                0,
                bytes.as_ptr(),
                bytes.len(),
                &ROOT_SIGNATURE_IIDS[0],
                &mut root_obj,
            ),
            S_OK
        );
        assert_eq!(blob(root_obj), Some(bytes));
        assert_eq!(blob_flags(blob(root_obj).unwrap()), Some((0x0100_0c01, 5)));

        let mut deser_ptr = std::ptr::null_mut();
        // SAFETY: local inputs and out slots, with the lengths they state.
        assert_eq!(
            unsafe {
                create_deserializer(bytes.as_ptr(), bytes.len(), &DESERIALIZER_IID, &mut deser_ptr)
            },
            S_OK
        );
        let deser = deser_ptr.cast_const().cast::<Object>();
        let get_desc = slot::<extern "win64" fn(This) -> *const Desc>(deser, 0x18);
        let read = unsafe { &*get_desc(deser) };
        assert_eq!(read.parameter_count, 5);
        assert_eq!(read.sampler_count, 1);
        assert_eq!(read.flags, 0x0100_0c01);

        let read_params =
            unsafe { std::slice::from_raw_parts(read.parameters.cast::<RootParameter>(), 5) };
        assert_eq!(read_params[0].parameter_type, PARAM_DESCRIPTOR_TABLE);
        assert_eq!(read_params[0].shader_visibility, 5);
        let tbl = unsafe { read_params[0].payload.descriptor_table };
        assert_eq!(tbl.num_descriptor_ranges, 2);
        let read_ranges = unsafe { std::slice::from_raw_parts(tbl.descriptor_ranges, 2) };
        assert_eq!(read_ranges, &ranges);

        assert_eq!(read_params[1].parameter_type, PARAM_32BIT_CONSTANTS);
        assert_eq!(
            unsafe { read_params[1].payload.constants },
            RootConstants {
                shader_register: 2,
                register_space: 1,
                num_32bit_values: 4
            }
        );
        assert_eq!(read_params[2].parameter_type, PARAM_CBV);
        assert_eq!(read_params[2].shader_visibility, 1);
        assert_eq!(
            unsafe { read_params[2].payload.descriptor },
            RootDescriptor {
                shader_register: 0,
                register_space: 0
            }
        );
        assert_eq!(read_params[3].parameter_type, PARAM_SRV);
        assert_eq!(
            unsafe { read_params[3].payload.descriptor },
            RootDescriptor {
                shader_register: 5,
                register_space: 2
            }
        );
        assert_eq!(read_params[4].parameter_type, PARAM_UAV);
        assert_eq!(
            unsafe { read_params[4].payload.descriptor },
            RootDescriptor {
                shader_register: 7,
                register_space: 4
            }
        );

        let read_samplers =
            unsafe { std::slice::from_raw_parts(read.samplers.cast::<StaticSamplerDesc>(), 1) };
        assert_eq!(read_samplers[0], samplers[0]);

        let mut vdeser_ptr = std::ptr::null_mut();
        // SAFETY: local inputs and out slots, with the lengths they state.
        assert_eq!(
            unsafe {
                create_versioned_deserializer(
                    bytes.as_ptr(),
                    bytes.len(),
                    &VERSIONED_DESERIALIZER_IID,
                    &mut vdeser_ptr
                )
            },
            S_OK
        );
        let vdeser = vdeser_ptr.cast_const().cast::<Object>();
        let get_at = slot::<
            extern "win64" fn(This, u32, *mut *const VersionedDesc) -> HRESULT,
        >(vdeser, 0x18);
        let get_unconverted =
            slot::<extern "win64" fn(This) -> *const VersionedDesc>(vdeser, 0x20);
        assert_eq!(unsafe { &*get_unconverted(vdeser) }.version, VERSION_1_0);

        let mut v11_ptr = std::ptr::null();
        assert_eq!(get_at(vdeser, VERSION_1_1, &mut v11_ptr), S_OK);
        let v11 = unsafe { &*v11_ptr };
        assert_eq!(v11.version, VERSION_1_1);
        let v11_params =
            unsafe { std::slice::from_raw_parts(v11.desc.parameters.cast::<RootParameter1>(), 5) };
        let v11_tbl = unsafe { v11_params[0].payload.descriptor_table };
        let v11_ranges = unsafe { std::slice::from_raw_parts(v11_tbl.descriptor_ranges, 2) };
        assert_eq!(v11_ranges[0].flags, V10_DEFAULT_RANGE_FLAGS);
        assert_eq!(v11_ranges[1].flags, V10_DEFAULT_RANGE_FLAGS);
        assert_eq!(
            unsafe { v11_params[2].payload.descriptor }.flags,
            V10_DEFAULT_DESCRIPTOR_FLAGS
        );
        assert_eq!(get_at(vdeser, 99, &mut v11_ptr), E_INVALIDARG);
        assert!(v11_ptr.is_null());

        assert_eq!(release_com(vdeser), 0);
        assert_eq!(release_com(deser), 0);
        assert_eq!(release_com(root_obj), 0);
        assert_eq!(release_com(blob_obj), 0);
    }

    #[test]
    fn v1_1_serialize_versioned_deserialize_and_native_shader_consumption() {
        let ranges1 = [DescriptorRange1 {
            range_type: RANGE_CBV,
            num_descriptors: 3,
            base_shader_register: 1,
            register_space: 2,
            flags: 0x8,
            offset_in_descriptors_from_table_start: 4,
        }];
        let params1 = [
            RootParameter1 {
                parameter_type: PARAM_DESCRIPTOR_TABLE,
                payload: RootParameter1Payload {
                    descriptor_table: RootDescriptorTable1 {
                        num_descriptor_ranges: 1,
                        descriptor_ranges: ranges1.as_ptr(),
                    },
                },
                shader_visibility: 0,
            },
            RootParameter1 {
                parameter_type: PARAM_SRV,
                payload: RootParameter1Payload {
                    descriptor: RootDescriptor1 {
                        shader_register: 4,
                        register_space: 0,
                        flags: 0x4,
                    },
                },
                shader_visibility: 5,
            },
        ];
        let vdesc = VersionedDesc {
            version: VERSION_1_1,
            desc: Desc {
                parameter_count: params1.len() as u32,
                parameters: params1.as_ptr().cast(),
                sampler_count: 0,
                samplers: std::ptr::null(),
                flags: 0x0200_0c00,
            },
        };
        let (mut blob_ptr, mut err) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: local inputs and out slots, with the lengths they state.
        assert_eq!(unsafe { serialize_versioned(&vdesc, &mut blob_ptr, &mut err) }, S_OK);
        assert!(err.is_null());
        let blob_obj = blob_ptr.cast_const().cast::<Object>();
        let bytes = blob_slice(blob_obj);

        let (flags, param_count) = blob_flags(bytes).unwrap();
        assert_eq!((flags, param_count), (0x0200_0c00, 2));

        let mut packet = [0u8; 0x1c];
        packet[0x0c..0x0e].copy_from_slice(&64u16.to_le_bytes());
        packet[0x0e..0x10].copy_from_slice(&1u16.to_le_bytes());
        packet[0x10..0x12].copy_from_slice(&1u16.to_le_bytes());
        packet[0x12..0x14].copy_from_slice(&(1u16 << 4).to_le_bytes());
        packet[0x18..0x1c].copy_from_slice(&(4u32 << 1).to_le_bytes());
        let code = 0xBF81_0000u32.to_le_bytes();
        let mut meta = vec![0u8; 0x18];
        meta[0..4].copy_from_slice(&0x403u32.to_le_bytes());
        meta[8..12].copy_from_slice(&1u32.to_le_bytes());
        let program =
            pengvin_shader::fspx_compute_slices(&packet, &[0; 16], &code, &meta, Some(flags))
                .unwrap();
        assert!(program.layout.iter().any(|p| {
            p.root == pengvin_shader::RootType::ResourceHeap && p.user_data == 2 && p.slot == 0xFE
        }));
        assert!(program.layout.iter().any(|p| {
            p.root == pengvin_shader::RootType::SamplerHeap && p.user_data == 3 && p.slot == 0xFF
        }));

        let mut vdeser_ptr = std::ptr::null_mut();
        // SAFETY: local inputs and out slots, with the lengths they state.
        assert_eq!(
            unsafe {
                create_deserializer(
                    bytes.as_ptr(),
                    bytes.len(),
                    &VERSIONED_DESERIALIZER_IID,
                    &mut vdeser_ptr
                )
            },
            S_OK
        );
        let vdeser = vdeser_ptr.cast_const().cast::<Object>();
        let get_at = slot::<
            extern "win64" fn(This, u32, *mut *const VersionedDesc) -> HRESULT,
        >(vdeser, 0x18);
        let get_unconverted =
            slot::<extern "win64" fn(This) -> *const VersionedDesc>(vdeser, 0x20);
        let unconv = unsafe { &*get_unconverted(vdeser) };
        assert_eq!(unconv.version, VERSION_1_1);
        assert_eq!(unconv.desc.flags, 0x0200_0c00);
        let unconv_params =
            unsafe { std::slice::from_raw_parts(unconv.desc.parameters.cast::<RootParameter1>(), 2) };
        let unconv_ranges = unsafe {
            std::slice::from_raw_parts(unconv_params[0].payload.descriptor_table.descriptor_ranges, 1)
        };
        assert_eq!(unconv_ranges[0], ranges1[0]);
        assert_eq!(
            unsafe { unconv_params[1].payload.descriptor },
            RootDescriptor1 {
                shader_register: 4,
                register_space: 0,
                flags: 0x4
            }
        );

        let mut v10_ptr = std::ptr::null();
        assert_eq!(get_at(vdeser, VERSION_1_0, &mut v10_ptr), S_OK);
        let v10 = unsafe { &*v10_ptr };
        assert_eq!(v10.version, VERSION_1_0);
        let v10_params =
            unsafe { std::slice::from_raw_parts(v10.desc.parameters.cast::<RootParameter>(), 2) };
        assert_eq!(
            unsafe { v10_params[1].payload.descriptor },
            RootDescriptor {
                shader_register: 4,
                register_space: 0
            }
        );

        let mut v12_ptr = std::ptr::null();
        assert_eq!(get_at(vdeser, VERSION_1_2, &mut v12_ptr), S_OK);
        assert_eq!(unsafe { &*v12_ptr }.version, VERSION_1_2);

        let mut deser_ptr = std::ptr::null_mut();
        // SAFETY: local inputs and out slots, with the lengths they state.
        assert_eq!(
            unsafe {
                create_deserializer(bytes.as_ptr(), bytes.len(), &DESERIALIZER_IID, &mut deser_ptr)
            },
            S_OK
        );
        let deser = deser_ptr.cast_const().cast::<Object>();
        let get_desc = slot::<extern "win64" fn(This) -> *const Desc>(deser, 0x18);
        let d10 = unsafe { &*get_desc(deser) };
        assert_eq!((d10.parameter_count, d10.flags), (2, 0x0200_0c00));

        assert_eq!(release_com(deser), 0);
        assert_eq!(release_com(vdeser), 0);
        assert_eq!(release_com(blob_obj), 0);
    }

}
