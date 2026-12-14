
use std::collections::BTreeMap;

use crate::dxbc::u32_at;
use crate::gfx10::{self, Fields, Operand};
use crate::native::{PS_INPUT_ATTR1_VALID, PS_INPUT_FLAT, PS_INPUT_FP16, StageIo, Usage};
use crate::{Container, FourCC, NativeProgram, ShaderError};

struct Signature<'a> {
    name: &'a [u8],
    index: u32,
    row: u8,
    component_type: u32,
    mask: u8,
}

fn generic_signature(bytes: &[u8]) -> Result<Vec<Signature<'_>>, ShaderError> {
    let count = u32_at(bytes, 0)? as usize;
    let start = u32_at(bytes, 4)? as usize;
    if start < 8 { return Err(ShaderError::Malformed("DXIL signature overlaps its header")) }
    let rows = count.checked_mul(32).and_then(|size| start.checked_add(size))
        .and_then(|end| bytes.get(start..end)).ok_or(ShaderError::Malformed("truncated DXIL signature"))?;
    let mut result = Vec::new();
    for row in rows.as_chunks::<32>().0 {
        if u32_at(row, 0)? != 0 || u32_at(row, 12)? != 0 {
            continue;
        }
        let name = bytes.get(u32_at(row, 4)? as usize..)
            .and_then(|s| s.split_inclusive(|&byte| byte == 0).next())
            .and_then(|s| s.strip_suffix(&[0])).ok_or(ShaderError::Malformed("invalid DXIL semantic name"))?;
        let Ok(register) = u8::try_from(u32_at(row, 20)?) else { continue };
        result.push(Signature { name, index: u32_at(row, 8)?, row: register, component_type: u32_at(row, 16)?, mask: row[24] & 0xf });
    }
    Ok(result)
}

pub struct MeshPixelLink {
    pub input_cntl: Vec<u32>,
    pub in_control: u32,
    pub vs_out_config: u32,
    pub pixel_code: Vec<u8>,
}

/// Matches semantic components by ordinal, not by the physical input/output mask; an unrecognized layout keeps the original path.
pub fn mesh_pixel_link(
    mesh_container: &Container<'_>, mesh: &NativeProgram,
    pixel_container: &Container<'_>, pixel: &NativeProgram,
) -> Result<Option<MeshPixelLink>, ShaderError> {
    let (StageIo::Ms(mesh), StageIo::Ps { inputs, .. }) = (&mesh.io, &pixel.io) else { return Ok(None) };
    let primitives: Vec<_> = mesh.outputs.iter().filter(|out| out.param & 0x80 != 0).collect();
    let Some(first) = primitives.iter().map(|out| out.param & 0x7f).min() else { return Ok(None) };
    let last = primitives.iter().map(|out| out.param & 0x7f).max().unwrap_or(first);
    let prim_count = u32::from(last - first) + 1;
    let count = inputs.iter().map(|input| u32::from(input.attr) + 1).max().unwrap_or(0);
    // The header-backed path uses a five-bit range/count. Param 0 as the first primitive
    // export cannot be expressed by its vertex-export count-minus-one convention.
    if first == 0 || last >= 32 || count == 0 || count > 31 || count + prim_count > 32 {
        return Ok(None);
    }
    if mesh.outputs.iter().any(|out| out.param & 0x80 == 0 && out.param >= first) {
        return Ok(None);
    }
    let (Some(src), Some(dst)) = (mesh_container.part(FourCC(*b"PSG1")), pixel_container.part(FourCC(*b"ISG1"))) else { return Ok(None) };
    let (src, dst) = (generic_signature(src.data)?, generic_signature(dst.data)?);
    let mut remap = BTreeMap::new();
    for sig in &src {
        let mut outputs = primitives.iter().filter(|out| out.row == sig.row);
        let Some(out) = outputs.next() else { continue };
        if outputs.next().is_some() || out.fp16 || out.usage != Usage::Generic { return Ok(None) }
        let mut matches = dst.iter().filter(|entry| entry.name.eq_ignore_ascii_case(sig.name) && entry.index == sig.index);
        let Some(read) = matches.next() else { continue };
        if matches.next().is_some() || read.component_type != sig.component_type || read.mask.count_ones() > sig.mask.count_ones() { return Ok(None) }
        let out_attr = count + u32::from((out.param & 0x7f) - first);
        let channels = |mask: u8| (0..4).filter(move |&c| mask & (1 << c) != 0);
        for (src_chan, dst_chan) in channels(sig.mask).zip(channels(read.mask)) {
            let mut candidates = inputs.iter().filter(|input| input.row == read.row && input.mask & (1 << dst_chan) != 0);
            let Some(input) = candidates.next() else { continue };
            if candidates.next().is_some() || !input.flat || input.fp16 || input.usage != Usage::Generic { return Ok(None) }
            if remap.insert((input.attr, dst_chan), (out_attr, src_chan)).is_some() { return Ok(None) }
        }
    }
    if remap.is_empty() { return Ok(None) }

    let mut pixel_code = pixel.patched_code();
    let mut touched = false;
    for inst in gfx10::decode(&pixel_code)? {
        let fields = inst.fields(pixel.wave64);
        let attr = match &fields {
            Fields::Vintrp { attr, .. } => *attr,
            Fields::Valu(v) => v.src.first().copied().unwrap_or(Operand::Const(0)),
            _ => continue,
        };
        let Operand::Attr { index, chan, .. } = attr else { continue };
        let Some(&(new_attr, new_chan)) = remap.get(&(index, chan)) else { continue };
        if inst.name() != Some("v_interp_mov_f32") || !matches!(fields, Fields::Vintrp { src: Operand::Const(2), .. }) { return Ok(None) }
        let word = u32_at(&pixel_code, inst.offset)?;
        let word = (word & !0xff00) | (new_attr << 10) | (u32::from(new_chan) << 8);
        pixel_code[inst.offset..inst.offset + 4].copy_from_slice(&word.to_le_bytes());
        touched = true;
    }
    if !touched { return Ok(None) }

    let mut input_cntl: Vec<u32> = (0..count).collect();
    for input in inputs {
        let bits = &mut input_cntl[usize::from(input.attr)];
        if input.flat { *bits |= PS_INPUT_FLAT; }
        if input.fp16 { *bits |= PS_INPUT_FP16; }
        if input.pack2 { *bits |= PS_INPUT_ATTR1_VALID; }
    }
    let in_control = count | (prim_count << 9);
    if crate::native::interpolation_matches(&pixel_code, &input_cntl, in_control, pixel.wave64).is_err() {
        return Ok(None);
    }
    Ok(Some(MeshPixelLink {
        input_cntl,
        in_control,
        vs_out_config: ((u32::from(first) - 1) << 1) | (prim_count << 8),
        pixel_code,
    }))
}

/// Where each pixel input of a vertex and pixel container pair comes from, matched by semantic (`OSG1`/`ISG1`): the `SPI_PS_INPUT_CNTL` words, attribute k reading the vertex shader's export `param` of the same semantic.
/// `None` where every input already reads its own index, or the pair is of another kind.
pub fn vertex_pixel_link(
    vs_container: &Container<'_>, vs: &NativeProgram, ps_container: &Container<'_>, ps: &NativeProgram,
) -> Result<Option<Vec<u32>>, ShaderError> {
    let (StageIo::Vs { outputs, .. }, StageIo::Ps { inputs, .. }) = (&vs.io, &ps.io) else { return Ok(None) };
    let (Some(src), Some(dst)) = (vs_container.part(FourCC(*b"OSG1")), ps_container.part(FourCC(*b"ISG1"))) else { return Ok(None) };
    let (src, dst) = (generic_signature(src.data)?, generic_signature(dst.data)?);
    let count = inputs.iter().map(|input| u32::from(input.attr) + 1).max().unwrap_or(0);
    if count == 0 || count > 32 {
        return Ok(None);
    }
    let mut input_cntl: Vec<u32> = (0..count).collect();
    let mut moved = false;
    for input in inputs {
        if input.pack2 || input.usage != Usage::Generic {
            return Ok(None);
        }
        let Some(read) = dst.iter().find(|entry| entry.row == input.row) else { return Ok(None) };
        let mut written = src.iter().filter(|entry| entry.name.eq_ignore_ascii_case(read.name) && entry.index == read.index);
        let (Some(sig), None) = (written.next(), written.next()) else { return Ok(None) };
        let mut exports = outputs.iter().filter(|out| out.row == sig.row);
        let (Some(out), None) = (exports.next(), exports.next()) else { return Ok(None) };
        if out.usage != Usage::Generic || out.param >= 32 || out.fp16 != input.fp16 {
            return Ok(None);
        }
        let bits = &mut input_cntl[usize::from(input.attr)];
        *bits = u32::from(out.param);
        if input.flat { *bits |= PS_INPUT_FLAT; }
        if input.fp16 { *bits |= PS_INPUT_FP16; }
        moved |= out.param != input.attr;
    }
    Ok(moved.then_some(input_cntl))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputElement {
    pub name: Vec<u8>,
    pub index: u32,
    pub format: u32,
    pub slot: u32,
    pub offset: u32,
    pub per_instance: bool,
    pub step: u32,
}

pub const APPEND_ALIGNED: u32 = u32::MAX;

fn vertex_format(dxgi: u32) -> Option<(u32, u32)> {
    Some(match dxgi {
        2 => (77, 16), 3 => (75, 16), 4 => (76, 16),
        6 => (74, 12), 7 => (72, 12), 8 => (73, 12),
        10 => (71, 8), 11 => (65, 8), 12 => (69, 8), 13 => (66, 8), 14 => (70, 8),
        16 => (64, 8), 17 => (62, 8), 18 => (63, 8),
        24 => (50, 4), 25 => (54, 4), 26 => (36, 4), 28 => (56, 4), 30 => (60, 4), 31 => (57, 4), 32 => (61, 4),
        34 => (29, 4), 35 => (23, 4), 36 => (27, 4), 37 => (24, 4), 38 => (28, 4),
        41 => (22, 4), 42 => (20, 4), 43 => (21, 4),
        49 => (14, 2), 50 => (18, 2), 51 => (15, 2), 52 => (19, 2),
        54 => (13, 2), 56 => (7, 2), 57 => (11, 2), 58 => (8, 2), 59 => (12, 2),
        61 => (1, 1), 62 => (5, 1), 63 => (2, 1), 64 => (6, 1),
        _ => return None,
    })
}

fn sgprs_named(fields: &Fields) -> u8 {
    let end = |o: &Operand| match *o {
        Operand::Scalar { code, dwords } if code < 106 => code + dwords,
        _ => 0,
    };
    let all: Vec<Operand> = match fields {
        Fields::Sop { dst, src, .. } => dst.iter().chain(src).copied().collect(),
        Fields::Smem { data, base, soffset, .. } => data.iter().copied().chain([*base, *soffset]).collect(),
        Fields::Valu(v) => v.dst.iter().chain(&v.carry).chain(&v.src).copied().collect(),
        Fields::Buffer { rsrc, soffset, .. } => vec![*rsrc, *soffset],
        Fields::Image { rsrc, sampler, .. } => std::iter::once(*rsrc).chain(*sampler).collect(),
        Fields::Flat { saddr, .. } => saddr.iter().copied().collect(),
        _ => Vec::new(),
    };
    all.iter().map(end).max().unwrap_or(0)
}

/// A vertex shader that calls its attribute fetch out of line (`s_swappc_b64 s[n:n+1], s[n:n+1]`) gets the fetch program here, appended and called directly (`s_call_b64`) as the console's own pipelines link it.
/// The program uses the console's vertex ABI (s[0:1] vertex buffer table, s2 vertex offset, s3 start instance, v0 and v3 vertex and instance index). `None` where the shader or layout is of another kind.
pub fn vertex_fetch_link(
    container: &Container<'_>, vs: &NativeProgram, elements: &[InputElement],
) -> Result<Option<Vec<u8>>, ShaderError> {
    let StageIo::Vs { inputs, .. } = &vs.io else { return Ok(None) };
    let mut code = vs.patched_code();
    let insts = gfx10::decode(&code)?;
    let mut calls = insts.iter().filter(|i| i.name() == Some("s_swappc_b64"));
    let (Some(call), None) = (calls.next(), calls.next()) else { return Ok(None) };
    let Fields::Sop { dst: Some(Operand::Scalar { code: ret, .. }), src, .. } = call.fields(vs.wave64) else { return Ok(None) };
    if !matches!(src.first(), Some(&Operand::Scalar { code, .. }) if code == ret) || ret >= 104 {
        return Ok(None);
    }
    let Some(signature) = container.part(FourCC(*b"ISG1")) else { return Ok(None) };
    let signature = generic_signature(signature.data)?;

    let mut ends = BTreeMap::new();
    let mut placed = Vec::with_capacity(elements.len());
    for e in elements {
        let Some((format, bytes)) = vertex_format(e.format) else { return Ok(None) };
        let end = ends.entry(e.slot).or_insert(0u32);
        let offset = if e.offset == APPEND_ALIGNED { *end } else { e.offset };
        *end = offset + bytes;
        placed.push((e, format, offset));
    }
    let mut loads = Vec::new();
    for sig in &signature {
        let mut matches = placed.iter().filter(|(e, ..)| e.name.eq_ignore_ascii_case(sig.name) && e.index == sig.index);
        let (Some(&(e, format, offset)), None) = (matches.next(), matches.next()) else { return Ok(None) };
        let Some(input) = inputs.iter().find(|i| i.row == sig.row && i.mask != 0) else { continue };
        if e.slot >= crate::native::VERTEX_TABLE_ENTRIES || offset > 0xfff || e.per_instance && e.step != 1 {
            return Ok(None);
        }
        let channels = 8 - input.mask.leading_zeros();
        if u32::from(input.vgpr) + channels > 256 {
            return Ok(None);
        }
        loads.push((e.per_instance, e.slot, offset, format, input.vgpr, channels));
    }
    if loads.is_empty() {
        return Ok(None);
    }
    loads.sort();
    let named = insts.iter().map(|i| sgprs_named(&i.fields(vs.wave64))).max().unwrap_or(0).max(ret + 2);
    let desc = named.next_multiple_of(4);
    if desc + 4 > 104 {
        return Ok(None);
    }

    let mut fetch: Vec<u32> = Vec::new();
    let mut slot = None;
    for (k, &(instance, s, offset, format, vgpr, channels)) in loads.iter().enumerate() {
        // The index goes in the destination of its class's last load, which reads it last.
        if k == 0 || loads[k - 1].0 != instance {
            let index = loads.iter().rev().find(|l| l.0 == instance).map_or(vgpr, |l| l.4);
            let (sys_s, sys_v) = if instance { (3, 3) } else { (2, 0) };
            fetch.push(0x25 << 25 | u32::from(index) << 17 | sys_v << 9 | sys_s); // v_add_nc_u32 index, s, v
        }
        if slot != Some(s) {
            slot = Some(s);
            // s_load_dwordx4 s[desc:desc+3], s[0:1], 16 * slot; s_waitcnt lgkmcnt(0)
            fetch.extend([0xf408_0000 | u32::from(desc) << 6, 0xfa00_0000 | (16 * s), 0xbf8c_c07f]);
        }
        let index = loads.iter().rev().find(|l| l.0 == instance).map_or(vgpr, |l| l.4);
        // tbuffer_load_format_<channels> v[vgpr..], index, s[desc:desc+3], 0 idxen offset format
        fetch.push(0x3a << 26 | format << 19 | (channels - 1) << 16 | 1 << 13 | offset);
        fetch.push(0x80 << 24 | u32::from(desc >> 2) << 16 | u32::from(vgpr) << 8 | u32::from(index));
    }
    fetch.push(0xbe80_2000 | u32::from(ret)); // s_setpc_b64 s[ret:ret+1]

    let after = call.offset + 4;
    let Ok(words) = i16::try_from((code.len() - after) / 4) else { return Ok(None) };
    let direct = 0xbb00_0000 | u32::from(ret) << 16 | u32::from(words as u16); // s_call_b64
    code[call.offset..after].copy_from_slice(&direct.to_le_bytes());
    code.extend(fetch.iter().flat_map(|w| w.to_le_bytes()));
    Ok(Some(code))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{MeshIo, PsInput, VsInput, VsOutput};
    use crate::{HwStage, Part};

    fn signature(name: &[u8], row: u8, mask: u8) -> Vec<u8> {
        let mut bytes = vec![0; 40];
        bytes[0] = 1; // One element, starting after the 8-byte header.
        bytes[4] = 8;
        bytes[12] = 40;
        bytes[24] = 1; // UINT32
        bytes[28] = row;
        bytes[32] = mask;
        bytes.extend_from_slice(name);
        bytes.push(0);
        bytes
    }

    fn container(kind: [u8; 4], data: &[u8]) -> Container<'_> {
        Container { digest: [0; 16], version: (1, 0), parts: vec![Part { fourcc: FourCC(kind), offset: 0, data }] }
    }

    fn program(stage: HwStage, io: StageIo, code: &[u32]) -> NativeProgram {
        NativeProgram { stage, io, code: code.iter().flat_map(|word| word.to_le_bytes()).collect(),
            wave64: true, vgprs: 4, float_mode: 0xc0, layout: Vec::new(), used: Vec::new() }
    }

    #[test]
    fn flat_mixed_row_moves_primitive_channels_by_component_ordinal() {
        let mesh = program(HwStage::Ms, StageIo::Ms(MeshIo {
            outputs: vec![VsOutput { usage: Usage::Generic, row: 0, param: 0x82, fp16: false, pack2: false }],
            clip_cntl: 0, threads: 64, max_vertices: 24, max_primitives: 24, topology: 2, lds_bytes: 0,
        }), &[]);
        let pixel = program(HwStage::Ps, StageIo::Ps {
            inputs: vec![PsInput { usage: Usage::Generic, row: 2, mask: 0xf, attr: 1, flat: true, fp16: false, pack2: false, row2: 0 }],
            input_addr: 0, db_shader_control: 0, per_sample: false, patches: Vec::new(), formats: None,
        }, &[0xc812_0402, 0xc812_0502, 0xc812_0702, 0xbf81_0000]);
        let outgoing = signature(b"MARKER", 0, 0b0101);
        let incoming = signature(b"marker", 2, 0b1010);
        let producer = container(*b"PSG1", &outgoing);
        let consumer = container(*b"ISG1", &incoming);
        let linked = mesh_pixel_link(&producer, &mesh, &consumer, &pixel).unwrap().unwrap();
        assert_eq!(linked.vs_out_config, 0x102);
        assert_eq!(linked.in_control, 0x202);
        assert_eq!(linked.input_cntl, [0, PS_INPUT_FLAT | 1]);
        assert_eq!(linked.pixel_code, [0xc812_0402u32, 0xc812_0802, 0xc812_0a02, 0xbf81_0000]
            .into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>());
        assert!(mesh_pixel_link(&producer, &mesh, &container(*b"ISG1", &signature(b"DIFFERENT", 2, 8)), &pixel).unwrap().is_none());
    }

    fn signatures(rows: &[(&[u8], u8, u8)]) -> Vec<u8> {
        let mut bytes = vec![0; 8 + 32 * rows.len()];
        bytes[0] = rows.len() as u8;
        bytes[4] = 8;
        for (k, &(name, row, mask)) in rows.iter().enumerate() {
            let at = 8 + 32 * k;
            let name_at = bytes.len() as u32;
            bytes[at + 4..at + 8].copy_from_slice(&name_at.to_le_bytes());
            bytes[at + 16] = 3; // FLOAT32
            bytes[at + 20] = row;
            bytes[at + 24] = mask;
            bytes.extend_from_slice(name);
            bytes.push(0);
        }
        bytes
    }

    #[test]
    fn pixel_inputs_read_the_vertex_export_of_their_semantic() {
        let out = |row, param| VsOutput { usage: Usage::Generic, row, param, fp16: false, pack2: false };
        let vs = program(HwStage::Vs, StageIo::Vs { inputs: Vec::new(), outputs: vec![out(1, 0), out(2, 1)] }, &[]);
        let ps = program(HwStage::Ps, StageIo::Ps {
            inputs: vec![PsInput { usage: Usage::Generic, row: 2, mask: 3, attr: 0, flat: false, fp16: false, pack2: false, row2: 0 }],
            input_addr: 0, db_shader_control: 0, per_sample: false, patches: Vec::new(), formats: None,
        }, &[]);
        let written = signatures(&[(b"SV_Position", 0, 15), (b"COLOR", 1, 15), (b"TEXCOORD", 2, 3)]);
        let read = signatures(&[(b"SV_Position", 0, 15), (b"COLOR", 1, 15), (b"TEXCOORD", 2, 3)]);
        let (osg1, isg1) = (container(*b"OSG1", &written), container(*b"ISG1", &read));
        assert_eq!(vertex_pixel_link(&osg1, &vs, &isg1, &ps).unwrap(), Some(vec![1]));
        let vs = program(HwStage::Vs, StageIo::Vs { inputs: Vec::new(), outputs: vec![out(2, 0), out(1, 1)] }, &[]);
        assert_eq!(vertex_pixel_link(&osg1, &vs, &isg1, &ps).unwrap(), None);
    }

    #[test]
    fn swappc_vertex_shader_calls_a_fetch_built_from_the_input_layout() {
        let words = [
            0xbe84_2104, // s_swappc_b64 s[4:5], s[4:5]
            0x7e0e_02f2, // v_mov_b32 v7, 1.0
            0xbf8c_3f70, // s_waitcnt vmcnt(0)
            0xf800_08cf, 0x0706_0504, // exp pos0, v4, v5, v6, v7 done
            0xbf81_0000, // s_endpgm
        ];
        let io = StageIo::Vs {
            inputs: vec![
                VsInput { usage: Usage::Generic, row: 0, mask: 0b0111, vgpr: 4 },
                VsInput { usage: Usage::Generic, row: 1, mask: 0b1111, vgpr: 8 },
                VsInput { usage: Usage::Generic, row: 2, mask: 0b0011, vgpr: 12 },
            ],
            outputs: Vec::new(),
        };
        let vs = program(HwStage::Vs, io, &words);
        let sig = signatures(&[(b"POSITION", 0, 7), (b"COLOR", 1, 15), (b"TEXCOORD", 2, 3)]);
        let isg1 = container(*b"ISG1", &sig);
        let element = |name: &[u8], format, offset| InputElement {
            name: name.to_vec(), index: 0, format, slot: 0, offset, per_instance: false, step: 0,
        };
        let layout = [element(b"POSITION", 6, 0), element(b"COLOR", 28, 12), element(b"TEXCOORD", 16, 16)];
        let linked = vertex_fetch_link(&isg1, &vs, &layout).unwrap().unwrap();
        let insts = gfx10::decode(&linked).unwrap();
        let names: Vec<_> = insts.iter().map(|i| i.name().unwrap()).collect();
        assert_eq!(names, [
            "s_call_b64", "v_mov_b32", "s_waitcnt", "exp", "s_endpgm",
            "v_add_nc_u32", "s_load_dwordx4", "s_waitcnt",
            "tbuffer_load_format_xyz", "tbuffer_load_format_xyzw", "tbuffer_load_format_xy",
            "s_setpc_b64",
        ]);
        let Fields::Sop { dst: Some(Operand::Scalar { code: 4, .. }), .. } = insts[0].fields(true) else { panic!("{:?}", insts[0].fields(true)) };
        let Fields::Smem { data: Some(Operand::Scalar { code: 8, dwords: 4 }), base: Operand::Scalar { code: 0, .. }, offset: 0, .. } = insts[6].fields(true) else { panic!("{:?}", insts[6].fields(true)) };
        let Fields::Valu(add) = insts[5].fields(true) else { panic!() };
        assert_eq!((add.dst, &add.src[..]), (Some(Operand::Vector { reg: 12, dwords: 1 }), &[Operand::Scalar { code: 2, dwords: 1 }, Operand::Vector { reg: 0, dwords: 1 }][..]));
        for (inst, (vgpr, dwords, offset, format)) in insts[8..11].iter().zip([(4, 3, 0, 74), (8, 4, 12, 56), (12, 2, 16, 64)]) {
            let Fields::Buffer { data, addr, rsrc, offset: at, idxen, format: f, .. } = inst.fields(true) else { panic!() };
            assert_eq!(data, Some(Operand::Vector { reg: vgpr, dwords }));
            assert_eq!(addr, Operand::Vector { reg: 12, dwords: 1 });
            assert_eq!(rsrc, Operand::Scalar { code: 8, dwords: 4 });
            assert_eq!((at, idxen, f), (offset, true, Some(format)));
        }
        let Fields::Sop { src, .. } = insts[11].fields(true) else { panic!() };
        assert_eq!(src.first(), Some(&Operand::Scalar { code: 4, dwords: 2 }));

        let loads = |code: &[u8]| {
            let opts = crate::ShaderOptions {
                stage: crate::ShaderStage::Vertex,
                target: crate::Target { gfx: crate::HostGfx::Gfx12, ..crate::Target::default() },
                vertex_buffer_extents: crate::spirv::HashedVertexExtents(true),
                ..crate::ShaderOptions::default()
            };
            let words = crate::translate_gfx10_to_spirv(code, &opts).unwrap().words;
            // OpExtInst of the RADV.raw_desc set: the card's own buffer loads.
            let (mut at, mut set, mut count) = (5, None, 0);
            while at < words.len() {
                let (len, op) = ((words[at] >> 16) as usize, words[at] & 0xffff);
                if op == 11 && words[at + 2..at + len].iter().flat_map(|w| w.to_le_bytes()).take(13).eq(*b"RADV.raw_desc") {
                    set = Some(words[at + 1]);
                }
                count += usize::from(op == 12 && set == Some(words[at + 3]));
                at += len;
            }
            count
        };
        assert_eq!((loads(&vs.patched_code()), loads(&linked)), (0, 3));

        assert!(vertex_fetch_link(&isg1, &vs, &layout[..2]).unwrap().is_none());
        let odd = [element(b"POSITION", 6, 0), element(b"COLOR", 87, 12), element(b"TEXCOORD", 16, 16)];
        assert!(vertex_fetch_link(&isg1, &vs, &odd).unwrap().is_none());
    }
}
