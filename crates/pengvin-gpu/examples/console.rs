use std::path::{Path, PathBuf};

use pengvin_gpu::vk::ffi::{
    VK_COMPARE_OP_LESS_OR_EQUAL, VK_FORMAT_A2B10G10R10_UNORM_PACK32, VK_FORMAT_B10G11R11_UFLOAT_PACK32, VK_FORMAT_R8G8B8A8_SNORM, VK_FORMAT_R8G8B8A8_UINT,
    VK_FORMAT_R8G8B8A8_UNORM, VK_FORMAT_R16_SFLOAT, VK_FORMAT_R16G16_SFLOAT, VK_FORMAT_R16G16_UNORM, VK_FORMAT_R16G16B16A16_SFLOAT, VK_FORMAT_R32_SFLOAT,
    VK_FORMAT_R32_UINT, VK_FORMAT_R32G32_SFLOAT, VK_FORMAT_R32G32B32A32_SFLOAT, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_VIEW_TYPE_2D,
    VK_IMAGE_VIEW_TYPE_CUBE, VK_SHADER_STAGE_FRAGMENT_BIT, VK_SHADER_STAGE_VERTEX_BIT, VkBufferView, VkComponentMapping, VkFormat, VkImageSubresourceRange,
    VkImageView, VkSampler,
};
use pengvin_gpu::d3d12x::{encode_typed_buffer_vsharp, encode_vertex_buffer_vsharp};
use pengvin_gpu::vk::harness::{Call, Canvas, Held, Runner, SAMPLED, STAGE_MESH, STAGE_TASK, Seen, Shader};
use pengvin_gpu::vk::{NativeImage, NativeImageDesc, SamplerDesc, VkBufferAlloc, VkContext};
use pengvin_shader::gfx10::exec::{APPROX, OPAQUE, Program};
use pengvin_shader::gfx10::decode;
use pengvin_shader::harness::corpus::stages;
use pengvin_shader::harness::dispatch::{self, PAGE, Shadow};
use pengvin_shader::native::ComputeIo;
use pengvin_shader::native::{StageIo, header, primitive_header};
use pengvin_shader::{Container, FourCC, HostGfx, HwStage, ShaderOptions, ShaderStage, Target, native_programs, translate_gfx10_to_spirv};

const USAGE: &str = "console DIR [NAME...]
  each cooked test under DIR, run twice on this card over the same memory: the
  console compiler's code through our translation, and the PC compiler's SPIR-V of the same
  source; where what the two left differs, in the shader's buffers for a dispatch and in the
  targets for a draw; a dispatch runs a third time, in the CPU interpreter of the console's code
  CONSOLE_LINES=N   how many differences of a test are shown (8)
  CONSOLE_WORDS=u1:410,u0:817 prints those buffer words of a dispatch as ours, the PC compiler's and
                    the interpreter's, whether or not they differ
  CONSOLE_SPIRV=DIR keeps each translation as <test>.spv (a draw's stages as <test>.<stage bit>.spv)
                    and what a draw left in each target, <test>.ours.<n>.bin and <test>.pc.<n>.bin
  b0's last 64 bytes hold the title address of each slot (b0, t0, t1, u0, u1), eight bytes each,
  for a program that hands the card an address itself (a BVH descriptor)";

const SLOTS: [(u32, bool, bool); 5] = [(0, true, false), (16, false, false), (17, false, false), (32, false, true), (33, false, true)];
const BYTES: usize = 64 << 10;
const BASE: u64 = 0x10_0000_0000;
const SPAN: u64 = 0x100_0000;
const GROUPS: [u32; 3] = [3, 2, 2];
const PLACES: usize = BYTES / 4 - 16;

const SPECIAL: [u32; 24] = [
    0x0000_0000, 0x8000_0000, 0x3f80_0000, 0xbf80_0000, 0x7f80_0000, 0xff80_0000, 0x7fc0_0000, 0x0000_0001, 0x807f_ffff, 0x0080_0000,
    0x7f7f_ffff, 0xff7f_ffff, 0x3f00_0000, 0x3fc0_0000, 0x4020_0000, 0xc020_0000, 0x437f_8000, 0x4380_0000, 0x3eff_ffff, 0x4b00_0001,
    0xcb00_0001, 0x4f00_0000, 0xdf00_0000, 0x3380_0000,
];

fn fill(slot: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9u32.wrapping_mul(slot as u32 + 1) | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let mut out = Vec::with_capacity(BYTES);
    for i in 0..BYTES / 4 {
        let random = next();
        let word = match slot {
            0 if i >= PLACES => placed(i - PLACES),
            2 if i % 4 == 0 => SPECIAL[i / 4 % SPECIAL.len()],
            2 => (random & 0x807f_ffff) | ((119 + (random >> 23 & 15)) << 23),
            3 | 4 => 0,
            _ => random,
        };
        out.extend_from_slice(&word.to_le_bytes());
    }
    out
}

fn placed(word: usize) -> u32 {
    let slot = word / 2;
    if slot >= SLOTS.len() {
        return 0;
    }
    let at = BASE + slot as u64 * SPAN;
    if word.is_multiple_of(2) { at as u32 } else { (at >> 32) as u32 }
}

fn layout(dir: &Path) -> Vec<(usize, usize)> {
    let text = std::fs::read_to_string(dir.join("abi.txt")).unwrap_or_default();
    let number = |block: &str, key: &str| block.split(key).nth(1).and_then(|r| r.split_whitespace().next()).and_then(|n| n.parse::<usize>().ok());
    text.split("rootsig_layout[")
        .skip(1)
        .filter_map(|block| {
            let block = block.split('}').next()?;
            if !block.contains("DX12_ROOT_DESCRIPTOR_64") {
                return None;
            }
            Some((number(block, "orig_rootsig_slot_id:")?, number(block, "allocated_offset:")?))
        })
        .collect()
}

fn samples_mips(dir: &Path) -> bool {
    let ranges = ranges(dir);
    let has = |want: &str, at: usize| ranges.iter().any(|(kind, register, ..)| kind == want && *register == at);
    !dir.join("draw.txt").exists() && has("SRV", 2) && has("SAMPLER", 0)
}

fn ranges(dir: &Path) -> Vec<(String, usize, usize, usize)> {
    let text = std::fs::read_to_string(dir.join("abi.txt")).unwrap_or_default();
    let field = |block: &str, key: &str| block.split(key).nth(1).and_then(|r| r.split_whitespace().next()).map(str::to_string);
    text.split("used_resource[")
        .skip(1)
        .filter_map(|block| {
            let block = block.split('}').next()?;
            if !block.contains("DX12_DESCRIPTOR_TABLE_RANGE") {
                return None;
            }
            let number = |key: &str| field(block, key).and_then(|n| n.parse::<usize>().ok());
            Some((field(block, "resource_type:")?, number("resource_lower_bound:")?, number("allocated_offset :")?, number("table_offset_dwords:")?))
        })
        .collect()
}

struct Writable {
    register: usize,
    ours: NativeImage,
    theirs: NativeImage,
    view: VkImageView,
    typed: Option<VkImageView>,
}

fn writable(runner: &Runner, register: usize) -> Result<Writable, String> {
    let &(_, dxgi, format, bytes) = WRITTEN.iter().find(|w| w.0 == register).ok_or(format!("no image at u{register}"))?;
    let desc = NativeImageDesc::tex2d(dxgi, WRITTEN_SIDE.0, WRITTEN_SIDE.1, 1);
    let texels = texels(16 + register as u32, (WRITTEN_SIDE.0 * WRITTEN_SIDE.1) as usize * bytes, false);
    let made = |side: &str| runner.written(desc, &texels).map_err(|e| format!("the image at u{register} for {side}: {e}"));
    let (ours, theirs) = (made("our translation")?, made("the PC compiler's shader")?);
    let range = VkImageSubresourceRange { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, baseMipLevel: 0, levelCount: 1, baseArrayLayer: 0, layerCount: 1 };
    let view = theirs
        .create_custom_view(VK_IMAGE_VIEW_TYPE_2D, format, VkComponentMapping::default(), range)
        .map_err(|e| format!("the PC compiler's view of u{register}: {e}"))?;
    let raw = matches!(dxgi, 17 | 42);
    let typed = if raw { None } else { Some(ours.create_custom_view(VK_IMAGE_VIEW_TYPE_2D, format, VkComponentMapping::default(), range).map_err(|e| format!("our view of u{register}: {e}"))?) };
    Ok(Writable { register, ours, theirs, view, typed })
}

impl Writable {
    fn release(self, ctx: &VkContext) {
        unsafe { (ctx.dev.destroy_image_view)(ctx.device, self.view, std::ptr::null()) };
        if let Some(view) = self.typed {
            unsafe { (ctx.dev.destroy_image_view)(ctx.device, view, std::ptr::null()) };
        }
        drop((self.ours, self.theirs));
    }
}

fn words(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c))
}

fn nan(bits: u32) -> bool {
    bits & 0x7f80_0000 == 0x7f80_0000 && bits & 0x007f_ffff != 0
}

const SIDE: u32 = 128;
const TABLES: u64 = 0x2000_0000;
const TABLE_BYTES: usize = 4096;
const VERTEX_TABLE: u64 = TABLES + 8 * TABLE_BYTES as u64;
const VERTEX_SLOTS: usize = 32;
const SPILL: u64 = TABLES + 7 * TABLE_BYTES as u64 + 1024;
const AMPLIFICATION_LEAD: u64 = 16;
const TEXTURES: usize = 6;
const SAMPLERS: usize = 6;
const FIRST_TEXTURE: u32 = 2;
const VK_FORMAT_R64_UINT: VkFormat = 110;
const WRITTEN: [(usize, u32, VkFormat, usize); 6] = [
    (2, 42, VK_FORMAT_R32_UINT, 4),
    (3, 17, VK_FORMAT_R64_UINT, 8),
    (4, 28, VK_FORMAT_R8G8B8A8_UNORM, 4),
    (5, 10, VK_FORMAT_R16G16B16A16_SFLOAT, 8),
    (6, 24, VK_FORMAT_A2B10G10R10_UNORM_PACK32, 4),
    (7, 26, VK_FORMAT_B10G11R11_UFLOAT_PACK32, 4),
];
const TYPED_READ: [(usize, usize, VkFormat, u32, u32); 9] = [
    (2, 1, VK_FORMAT_B10G11R11_UFLOAT_PACK32, 26, 4),
    (8, 2, VK_FORMAT_R32_SFLOAT, 41, 4),
    (9, 2, VK_FORMAT_R32G32_SFLOAT, 16, 8),
    (10, 2, VK_FORMAT_R32G32B32A32_SFLOAT, 2, 16),
    (11, 1, VK_FORMAT_R16G16_SFLOAT, 34, 4),
    (12, 1, VK_FORMAT_R8G8B8A8_UNORM, 28, 4),
    (13, 1, VK_FORMAT_R16G16B16A16_SFLOAT, 10, 8),
    (14, 1, VK_FORMAT_A2B10G10R10_UNORM_PACK32, 24, 4),
    (15, 1, VK_FORMAT_R8G8B8A8_SNORM, 31, 4),
];
const TYPED_WRITTEN: [(usize, VkFormat, u32, u32); 8] = [
    (8, VK_FORMAT_R32_SFLOAT, 41, 4),
    (9, VK_FORMAT_R32G32_SFLOAT, 16, 8),
    (10, VK_FORMAT_R32G32B32A32_SFLOAT, 2, 16),
    (11, VK_FORMAT_R16_SFLOAT, 54, 2),
    (12, VK_FORMAT_R8G8B8A8_UNORM, 28, 4),
    (13, VK_FORMAT_R16G16B16A16_SFLOAT, 10, 8),
    (14, VK_FORMAT_R16G16_UNORM, 35, 4),
    (15, VK_FORMAT_R8G8B8A8_UINT, 30, 4),
];
const DEFAULT_MAPPING: u32 = 0x1688;
const TYPED_SLOT: usize = 4;
const TYPED_PIECE: usize = BYTES / TYPED_WRITTEN.len();
const WRITTEN_SIDE: (u32, u32) = (64, 96);
const DXGI: [(&str, u32); 21] = [
    ("R32G32B32A32_FLOAT", 2),
    ("R32G32B32A32_UINT", 3),
    ("R32G32B32A32_SINT", 4),
    ("R16G16B16A16_FLOAT", 10),
    ("R16G16B16A16_UNORM", 11),
    ("R16G16B16A16_UINT", 12),
    ("R16G16B16A16_SNORM", 13),
    ("R16G16B16A16_SINT", 14),
    ("R32G32_FLOAT", 16),
    ("R10G10B10A2_UNORM", 24),
    ("R11G11B10_FLOAT", 26),
    ("R8G8B8A8_UNORM", 28),
    ("R8G8B8A8_UNORM_SRGB", 29),
    ("R8G8B8A8_UINT", 30),
    ("R8G8B8A8_SNORM", 31),
    ("R16G16_FLOAT", 34),
    ("D32_FLOAT", 40),
    ("R32_FLOAT", 41),
    ("R32_UINT", 42),
    ("R16_FLOAT", 54),
    ("R8_UNORM", 61),
];

fn dxgi(name: &str) -> Option<u32> {
    DXGI.iter().find(|f| f.0 == name).map(|f| f.1)
}

struct Scene {
    textures: Vec<NativeImage>,
    views: Vec<VkImageView>,
    samplers: Vec<(VkSampler, [u32; 4])>,
}

fn texels(seed: u32, bytes: usize, real: bool) -> Vec<u8> {
    let mut state = 0x85eb_ca6bu32.wrapping_mul(seed + 1) | 1;
    let mut out = Vec::with_capacity(bytes);
    while out.len() < bytes {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let word = if real { ((state >> 8) as f32 / 8_388_608.0 - 1.0).to_bits() } else { state };
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.truncate(bytes);
    out
}

fn depths(seed: u32, count: usize) -> Vec<u8> {
    texels(seed, 4 * count, false).as_chunks::<4>().0.iter().flat_map(|w| ((u32::from_le_bytes(*w) >> 8) as f32 / 16_777_216.0).to_le_bytes()).collect()
}

fn chain(side: u32, layers: u32, deep: bool) -> usize {
    (0..32)
        .map(|mip| (side >> mip, mip))
        .take_while(|&(w, _)| w > 0)
        .map(|(w, _)| (w * w * if deep { w } else { layers }) as usize)
        .sum()
}

impl Scene {
    fn new(ctx: &'static VkContext, runner: &Runner) -> Self {
        let made = [
            (NativeImageDesc::tex2d(28, 32, 32, 6), texels(1, 4 * chain(32, 1, false), false)),
            (NativeImageDesc::tex2d(2, 16, 16, 1), texels(2, 16 * 16 * 16, true)),
            (NativeImageDesc::tex2d_array(28, 16, 16, 4, 5), texels(3, 4 * chain(16, 4, false), false)),
            (NativeImageDesc::tex3d(28, 8, 8, 8, 4), texels(4, 4 * chain(8, 1, true), false)),
            (NativeImageDesc { is_cube: true, ..NativeImageDesc::tex2d_array(28, 16, 16, 6, 5) }, texels(5, 4 * chain(16, 6, false), false)),
            (NativeImageDesc::tex2d(40, 32, 32, 1), depths(6, 32 * 32)),
        ];
        let textures: Vec<NativeImage> = made.into_iter().map(|(desc, bytes)| runner.texture(desc, &bytes).expect("a texture")).collect();
        let cube = VkImageSubresourceRange { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, baseMipLevel: 0, levelCount: 5, baseArrayLayer: 0, layerCount: 6 };
        let views = textures
            .iter()
            .map(|t| match t.desc.is_cube {
                true => t.create_custom_view(VK_IMAGE_VIEW_TYPE_CUBE, t.format_info.vk_format, VkComponentMapping::default(), cube).expect("a cube view"),
                false => t.default_view,
            })
            .collect();
        let linear = SamplerDesc::default();
        let kinds = [
            linear,
            SamplerDesc { mag_filter: 0, min_filter: 0, mipmap_mode: 0, address_u: 2, address_v: 2, address_w: 2, ..linear },
            SamplerDesc { address_u: 2, address_v: 2, address_w: 2, ..linear }.with_lod_range(1.0, 3.0),
            SamplerDesc { address_u: 1, address_v: 1, address_w: 1, mipmap_mode: 0, ..linear }.with_mip_lod_bias(0.75),
            SamplerDesc { address_u: 2, address_v: 2, address_w: 2, compare_enable: true, compare_op: VK_COMPARE_OP_LESS_OR_EQUAL, ..linear },
            // Gather ignores min/mag filtering. A separate clamp sampler uses linear coordinate
            // rounding on RDNA2, where a Vulkan point sampler can set TRUNC_COORD in raw S#.
            SamplerDesc { mipmap_mode: 0, address_u: 2, address_v: 2, address_w: 2, ..linear },
        ];
        let samplers = kinds.iter().map(|k| ctx.descriptors().sampler_ssharp(k).expect("a sampler")).collect();
        Self { textures, views, samplers }
    }
}

struct Recipe {
    stages: Vec<String>,
    targets: Vec<String>,
    depth: Option<String>,
    call: Call,
    quad_hidden: u32,
    params: Vec<(bool, usize, Vec<String>)>,
    samples: u32,
    expected_uav: Vec<(usize, usize, u32)>,
    vertex_buffers: Vec<VertexBuffer>,
}

struct VertexBuffer {
    slot: usize,
    source: usize,
    stride: u32,
    bytes: u32,
}

fn recipe(dir: &Path) -> Option<Recipe> {
    let text = std::fs::read_to_string(dir.join("draw.txt")).ok()?;
    let mut out = Recipe { stages: Vec::new(), targets: Vec::new(), depth: None, call: Call::Mesh([1, 1, 1]), quad_hidden: 0, params: Vec::new(), samples: 1, expected_uav: Vec::new(), vertex_buffers: Vec::new() };
    for line in text.lines() {
        let words: Vec<String> = line.split_whitespace().map(str::to_string).collect();
        let number = |k: usize| words.get(k).and_then(|w| w.parse::<u32>().ok());
        match words.first().map(String::as_str) {
            Some("stages") => out.stages = words[1..].to_vec(),
            Some("targets") => out.targets = words[1..].to_vec(),
            Some("depth") => out.depth = words.get(1).cloned(),
            Some("vertex_buffer") => {
                let slot = number(1)? as usize;
                let source = match words.get(2)?.as_str() {
                    "t0" => 1,
                    "t1" => 2,
                    _ => return None,
                };
                let (stride, bytes) = (number(3)?, number(4)?);
                if slot >= VERTEX_SLOTS || stride >= (1 << 14) || bytes as usize > BYTES || out.vertex_buffers.iter().any(|v| v.slot == slot) {
                    return None;
                }
                out.vertex_buffers.push(VertexBuffer { slot, source, stride, bytes });
            }
            Some("expect_uav") => {
                let (slot, word, value) = (number(1)? as usize, number(2)? as usize, number(3)?);
                if slot >= 2 || word >= BYTES / 4 {
                    return None;
                }
                out.expected_uav.push((slot, word, value));
            }
            Some("samples") => out.samples = number(1)?,
            Some("quad_hidden") => out.quad_hidden = number(1).filter(|n| *n <= 15)?,
            Some("draw") => out.call = Call::Vertices { count: number(1)?, instances: number(2).unwrap_or(1) },
            Some("groups") => out.call = Call::Mesh([number(1)?, number(2).unwrap_or(1), number(3).unwrap_or(1)]),
            Some(place @ ("param" | "spill")) => out.params.push((place == "spill", number(1)? as usize, words[2..].to_vec())),
            _ => {}
        }
    }
    Some(out)
}

fn bit(stage: &str) -> u32 {
    match stage {
        "as" => STAGE_TASK,
        "ms" | "prim" => STAGE_MESH,
        "vs" => VK_SHADER_STAGE_VERTEX_BIT,
        _ => VK_SHADER_STAGE_FRAGMENT_BIT,
    }
}

fn kinds(targets: &[String]) -> [u8; 8] {
    let mut out = [0u8; 8];
    for (k, name) in targets.iter().enumerate().take(8) {
        out[k] = if name.ends_with("_UINT") { 1 } else if name.ends_with("_SINT") { 2 } else { 0 };
    }
    out
}

/// The SDK serializer splits the fetch program out and leaves a runtime-resolved `s_swappc` in the vertex stage.
fn link_vertex_fetch(code: &mut Vec<u8>, fetch: &[u8]) -> Result<(), String> {
    let insts = decode(code).map_err(|e| e.to_string())?;
    let calls: Vec<_> = insts.iter().filter(|inst| inst.name() == Some("s_swappc_b64")).collect();
    let [call] = calls.as_slice() else { return Err("expected one SDK vertex-fetch call".into()) };
    let ret = decode(fetch).map_err(|e| e.to_string())?;
    let sgpr = call.words[0] & 0x007f_0000;
    let source = call.words[0] & 0xff;
    if source >= 0x66 || source & 1 != 0 || sgpr >> 16 != source
        || ret.last().is_none_or(|r| r.name() != Some("s_setpc_b64") || r.words[0] & 0xff != source || r.offset + 4 != fetch.len())
    {
        return Err("unexpected SDK vertex-fetch call or return registers".into());
    }
    let after = call.offset + 4;
    let words = code.len().checked_sub(after).and_then(|n| i16::try_from(n / 4).ok()).ok_or("the SDK fetch program does not fit a relative call")?;
    let direct = 0xbb00_0000 | sgpr | u32::from(words as u16); // s_call_b64
    code[call.offset..after].copy_from_slice(&direct.to_le_bytes());
    code.extend_from_slice(fetch);
    Ok(())
}

#[cfg(test)]
mod vertex_fetch_tests {
    use super::link_vertex_fetch;

    fn code(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}

fn serialized(dir: &Path, host: HostGfx, recipe: &Recipe) -> Result<Vec<(u32, Vec<u8>, ShaderOptions)>, String> {
    let piece = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("w1_"))
        .and_then(|e| std::fs::read(e.path()).ok())
        .ok_or("no pipeline header among the cooked pieces")?;
    let word = |at: usize| piece.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
    let users = |at: usize| (word(at) >> 1 & 0x1f) as u8;
    let mut found = stages(dir);
    if !recipe.vertex_buffers.is_empty() {
        let mut fetches = std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("w29_"));
        let fetch = fetches.next().ok_or("the SDK did not serialize a vertex-fetch program")?;
        if fetches.next().is_some() {
            return Err("more than one serialized vertex-fetch program".into());
        }
        let fetch = std::fs::read(fetch.path()).map_err(|e| e.to_string())?;
        let vs = found.iter_mut().find(|s| s.label == "vs").ok_or("no vertex stage for the SDK fetch program")?;
        link_vertex_fetch(&mut vs.code, &fetch)?;
    }
    let shift = if found.iter().any(|s| s.label == "prim") { primitive_header::STATE_SHIFT } else { 0 };
    let piece = |e: &std::fs::DirEntry| {
        let name = e.file_name().to_string_lossy().into_owned();
        name.strip_prefix('w').and_then(|n| n.split_once('_')).is_some_and(|(word, _)| {
            word.parse::<u32>().is_ok_and(|w| w >= 5 && (recipe.vertex_buffers.is_empty() || w != 29))
        })
    };
    let wanted = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(piece).count() / 2;
    if found.len() != wanted {
        return Err(format!("{} of the pipeline's {wanted} stages are read (a stage our reading of the header refuses)", found.len()));
    }
    Ok(found
        .into_iter()
        .map(|stage| {
            let mut options = stage.options;
            options.target.gfx = host;
            match options.stage {
                ShaderStage::Pixel => {
                    options.user_sgpr_base = 32;
                    options.user_sgpr_count = users(header::PS_RSRC2);
                    options.ps_output_kinds = kinds(&recipe.targets);
                    options.ps_baryc_cntl = word(header::DB_SHADER_CONTROL + 4 + shift);
                }
                ShaderStage::Vertex => {
                    options.user_sgpr_count = users(header::VS_RSRC2);
                    options.vertex_buffer_extents.0 = !recipe.vertex_buffers.is_empty();
                }
                _ => {}
            }
            (bit(stage.label), stage.code, options)
        })
        .collect())
}

fn contained(dir: &Path, host: HostGfx, recipe: &Recipe) -> Result<Vec<(u32, Vec<u8>, ShaderOptions)>, String> {
    let mut out = Vec::new();
    let mut payload = 0;
    let (mut mesh, mut pixel) = (None, None);
    for name in &recipe.stages {
        let bytes = std::fs::read(dir.join(format!("{name}.cso"))).map_err(|e| format!("{name}.cso: {e}"))?;
        let container = Container::parse(&bytes).map_err(|e| e.to_string())?;
        let part = container.part(FourCC(*b"DXIL")).ok_or("a container without the compiler's programs")?;
        let programs = native_programs(part.data).map_err(|e| format!("our reading of {name}.cso refused it: {e}"))?;
        let wanted: &[HwStage] = match name.as_str() {
            "as" => &[HwStage::As],
            "ms" => &[HwStage::Ms, HwStage::Gs],
            "vs" => &[HwStage::Vs, HwStage::Es, HwStage::Gs],
            _ => &[HwStage::Ps],
        };
        let program = wanted.iter().find_map(|w| programs.iter().find(|p| p.stage == *w)).ok_or(format!("{name}.cso holds no program of its stage"))?;
        let mut options = ShaderOptions {
            stage: ShaderStage::from(program.stage),
            wave64: program.wave64,
            vgprs: program.vgprs,
            float_mode: program.float_mode,
            user_sgpr_count: 30,
            workgroup_size: [1, 1, 1],
            mesh_max_vertices: 1,
            mesh_max_primitives: 1,
            target: Target { gfx: host, ..Target::default() },
            ..ShaderOptions::default()
        };
        match &program.io {
            StageIo::Ps { input_addr, db_shader_control, per_sample, formats, .. } => {
                options.ps_input_addr = *input_addr;
                options.db_shader_control = *db_shader_control;
                options.ps_per_sample = *per_sample;
                if let Some(f) = formats {
                    options.ps_col_format = f.col;
                    options.ps_z_format = f.z;
                }
                options.user_sgpr_base = 32;
                options.ps_output_kinds = kinds(&recipe.targets);
            }
            StageIo::Ms(ms) => {
                options.lds_bytes = ms.lds_bytes;
                options.workgroup_size = [ms.threads.max(1), 1, 1];
                options.mesh_max_vertices = ms.max_vertices.clamp(1, 256);
                options.mesh_max_primitives = ms.max_primitives.clamp(1, 256);
                options.vs_clip_cntl = ms.clip_cntl;
                options.ngg_es_verts = ms.threads;
                options.payload_bytes = payload;
            }
            StageIo::As(io) => {
                options.user_sgpr_count = io.cs.user_sgprs().min(32);
                options.lds_bytes = io.cs.lds_bytes();
                options.workgroup_size = io.cs.threads.map(|t| t.max(1));
                options.compute_rsrc2 = io.cs.rsrc2;
                options.payload_bytes = io.payload_bytes;
                payload = io.payload_bytes;
            }
            _ => {}
        }
        let code = program.patched_code();
        match program.stage {
            HwStage::Ms => mesh = Some((out.len(), program.clone(), bytes)),
            HwStage::Ps => pixel = Some((out.len(), program.clone(), bytes)),
            _ => {}
        }
        out.push((bit(name), code, options));
    }
    if let (Some((ms, mesh, mesh_bytes)), Some((ps, pixel, pixel_bytes))) = (mesh, pixel) {
        let mesh_container = Container::parse(&mesh_bytes).map_err(|e| e.to_string())?;
        let pixel_container = Container::parse(&pixel_bytes).map_err(|e| e.to_string())?;
        if let Some(link) = pengvin_shader::linkage::mesh_pixel_link(&mesh_container, &mesh, &pixel_container, &pixel).map_err(|e| e.to_string())? {
            let po = &out[ps].2;
            let splits = pengvin_shader::spirv::pixel_splits(&link.pixel_code, &link.input_cntl, link.in_control, po);
            pengvin_shader::spirv::read_by_pixel(&mut out[ms].2, &link.input_cntl, link.in_control, link.vs_out_config, &splits);
            out[ps].2.ps_input_splits = splits;
            out[ps].1 = link.pixel_code;
            out[ps].2.ps_input_cntl = link.input_cntl;
            out[ps].2.ps_in_control = link.in_control;
        }
    }
    Ok(out)
}

struct Draws<'a> {
    runner: &'a Runner,
    host: HostGfx,
    scene: &'a Scene,
    buffers: &'a [VkBufferAlloc],
}

impl Draws<'_> {
    fn push(&self, recipe: &Recipe) -> Result<[u32; 64], String> {
        let mut user = [0u32; 32];
        let mut tables = 0;
        let mut spills = false;
        for (spilled, at, what) in &recipe.params {
            let number = |k: usize| what.get(k).and_then(|w| w.parse::<usize>().ok()).unwrap_or(0);
            let address = |slot: usize| BASE + slot as u64 * SPAN;
            let table = what.first().map(String::as_str) == Some("table");
            let value = match what.first().map(String::as_str) {
                Some("cbv") if number(1) == 0 => address(0),
                Some("srv") if number(1) < 2 => address(1 + number(1)),
                Some("uav") if number(1) < 2 => address(3 + number(1)),
                Some("table") => {
                    let table = TABLES + (tables * TABLE_BYTES) as u64;
                    tables += 1;
                    for range in what[1..].chunks(4) {
                        let n = |k: usize| range.get(k).and_then(|w| w.parse::<usize>().ok()).unwrap_or(0);
                        for k in 0..n(2) {
                            let register = n(1) + k;
                            let (words, step): (Vec<u32>, usize) = match range[0].as_str() {
                                "srv" => match register.checked_sub(FIRST_TEXTURE as usize).and_then(|t| self.scene.views.get(t)) {
                                    Some(&view) => (self.host.title_tsharp(self.runner.context().descriptors().sampled_image_tsharp(view, SAMPLED)).to_vec(), 32),
                                    None => return Err(format!("no texture at t{register}")),
                                },
                                "sampler" => match self.scene.samplers.get(register) {
                                    Some(s) => (s.1.to_vec(), 16),
                                    None => return Err(format!("no sampler at s{register}")),
                                },
                                other => return Err(format!("a table of {other} descriptors")),
                            };
                            let to = (table as usize + step * (n(3) + k)) as *mut u32;
                            unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len()) };
                        }
                    }
                    table
                }
                _ => return Err(format!("a root parameter this scene does not hold: {}", what.join(" "))),
            };
            let halves = [value as u32, (value >> 32) as u32];
            let dwords = if table { 1 } else { 2 };
            if *spilled {
                if at + dwords > 64 {
                    return Err(format!("a root parameter at spilled dword {at}"));
                }
                spills = true;
                unsafe { std::ptr::copy_nonoverlapping(halves.as_ptr(), (SPILL as usize + 4 * at) as *mut u32, dwords) };
            } else {
                if at + dwords > 32 {
                    return Err(format!("a root parameter at user dword {at}"));
                }
                user[*at..at + dwords].copy_from_slice(&halves[..dwords]);
            }
        }
        if spills {
            user[0] = SPILL as u32;
            user[1] = (SPILL >> 32) as u32;
        }
        let mut push = [0u32; 64];
        push[..32].copy_from_slice(&user);
        push[32..].copy_from_slice(&user);
        if !recipe.vertex_buffers.is_empty() {
            let mut table = [[0; 4]; VERTEX_SLOTS];
            let mut sizes = [0; VERTEX_SLOTS];
            for v in &recipe.vertex_buffers {
                table[v.slot] = encode_vertex_buffer_vsharp(BASE + v.source as u64 * SPAN, v.bytes, v.stride);
                sizes[v.slot] = v.bytes;
            }
            unsafe {
                let base = VERTEX_TABLE as *mut [u32; 4];
                std::ptr::copy_nonoverlapping(table.as_ptr(), base, VERTEX_SLOTS);
                std::ptr::copy_nonoverlapping(sizes.as_ptr(), base.add(VERTEX_SLOTS).cast::<u32>(), VERTEX_SLOTS);
            }
            push[0] = VERTEX_TABLE as u32;
            push[1] = (VERTEX_TABLE >> 32) as u32;
            push[2] = 0;
        }
        if recipe.stages.iter().any(|s| s == "as") {
            let lead = SPILL - 4 * AMPLIFICATION_LEAD;
            let at = pengvin_shader::spirv::AMPLIFICATION_TABLE as usize;
            push[at] = lead as u32;
            push[at + 1] = (lead >> 32) as u32;
        }
        if recipe.quad_hidden != 0 {
            push[pengvin_shader::spirv::QUAD_HIDDEN as usize] = recipe.quad_hidden;
        }
        Ok(push)
    }

    fn seen(&self) -> Vec<Seen<'_>> {
        let mut seen = vec![
            Seen { binding: 0, held: Held::Uniform(&self.buffers[0]) },
            Seen { binding: 16, held: Held::Storage(&self.buffers[1]) },
            Seen { binding: 17, held: Held::Storage(&self.buffers[2]) },
            Seen { binding: 32, held: Held::Storage(&self.buffers[3]) },
            Seen { binding: 33, held: Held::Storage(&self.buffers[4]) },
        ];
        for (k, &view) in self.scene.views.iter().enumerate() {
            seen.push(Seen { binding: 16 + FIRST_TEXTURE + k as u32, held: Held::Image(view) });
        }
        for (k, sampler) in self.scene.samplers.iter().enumerate() {
            seen.push(Seen { binding: 48 + k as u32, held: Held::Sampler(sampler.0) });
        }
        seen
    }

    fn both(&self, dir: &Path, name: &str, recipe: &Recipe, canvas: &Canvas) -> Result<(Vec<Vec<u8>>, Vec<Vec<u8>>), String> {
        let cooked = if dir.join("desc.bin").exists() { contained(dir, self.host, recipe)? } else { serialized(dir, self.host, recipe)? };
        let translated: Vec<(u32, bool, Vec<u32>)> = cooked
            .into_iter()
            .map(|(stage, code, mut options)| {
                if stage == VK_SHADER_STAGE_FRAGMENT_BIT {
                    options.target.quad_mask_word = recipe.quad_hidden != 0;
                }
                self.runner.context().host().shader_facts.apply(&mut options.target);
                options.target.native_mix_f16 = self.runner.context().host().native_mix_f16;
                let compiled = translate_gfx10_to_spirv(&code, &options).map_err(|e| format!("our translation refused stage {stage:#x}: {e}"))?;
                if let Ok(to) = std::env::var("CONSOLE_SPIRV") {
                    let bytes: Vec<u8> = compiled.words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let _ = std::fs::write(Path::new(&to).join(format!("{name}.{stage:x}.spv")), bytes);
                }
                Ok((stage, options.wave64, compiled.words))
            })
            .collect::<Result<_, String>>()?;
        let push = self.push(recipe)?;
        let shaders: Vec<Shader> =
            translated.iter().map(|(stage, wave64, words)| Shader { stage: *stage, lanes: Some(if *wave64 { 64 } else { 32 }), words }).collect();
        let title = self.runner.drawn_title(&shaders, canvas).map_err(|e| format!("our translation did not build: {e}"))?;
        let ours = self.runner.draw(&title, canvas, Some(&push), &[], &recipe.call).map_err(|e| format!("our translation did not draw: {e}"));
        self.runner.destroy_drawn(title);
        let ours = ours?;

        let native: Vec<(u32, Vec<u32>)> = recipe
            .stages
            .iter()
            .map(|stage| (bit(stage), words(&std::fs::read(dir.join(format!("{stage}.spv"))).unwrap_or_default()).collect()))
            .collect();
        let shaders: Vec<Shader> = native.iter().map(|(stage, words)| Shader { stage: *stage, lanes: None, words }).collect();
        let seen = self.seen();
        let pc = self.runner.drawn_native(&shaders, canvas, &seen).map_err(|e| format!("the PC compiler's shaders did not build: {e}"))?;
        let theirs = self.runner.draw(&pc, canvas, None, &seen, &recipe.call).map_err(|e| format!("the PC compiler's shaders did not draw: {e}"));
        self.runner.destroy_drawn(pc);
        Ok((ours, theirs?))
    }

    fn check(&self, dir: &Path, name: &str) -> (bool, String) {
        let Some(recipe) = recipe(dir) else {
            return (false, "NOT RUN: no draw.txt beside the cooked pipeline".into());
        };
        let formats: Option<Vec<u32>> = recipe.targets.iter().map(|t| dxgi(t)).collect();
        let (Some(formats), depth) = (formats, recipe.depth.as_deref().map(dxgi)) else {
            return (false, "NOT RUN: a target format this does not know".into());
        };
        if depth == Some(None) {
            return (false, "NOT RUN: a depth format this does not know".into());
        }
        let canvas = match self.runner.sampled_canvas(&formats, depth.flatten(), SIDE, SIDE, recipe.samples) {
            Ok(canvas) => canvas,
            Err(why) => return (false, format!("NOT RUN: no targets: {why}")),
        };
        let (ours, theirs) = match self.both(dir, name, &recipe, &canvas) {
            Ok(both) => both,
            Err(why) => return (false, format!("NOT RUN: {why}")),
        };
        if let Ok(to) = std::env::var("CONSOLE_SPIRV") {
            for (side, targets) in [("ours", &ours), ("pc", &theirs)] {
                for (k, bytes) in targets.iter().enumerate() {
                    let _ = std::fs::write(Path::new(&to).join(format!("{name}.{side}.{k}.bin")), bytes);
                }
            }
        }
        let limit = std::env::var("CONSOLE_LINES").ok().and_then(|n| n.parse().ok()).unwrap_or(8);
        let mut lines = Vec::new();
        let (mut count, mut drawn, mut texels) = (0usize, 0usize, 0usize);
        let mut apart = Some(0u32);
        for (k, (a, b)) in ours.iter().zip(&theirs).enumerate() {
            let target = recipe.targets.get(k).map_or("depth", String::as_str);
            let step = a.len() / (SIDE * SIDE) as usize;
            let real = target == "depth" || (target.starts_with("R32") && target.ends_with("_FLOAT"));
            let cleared = if recipe.samples > 1 { [1.0f32, 0.0, 0.0, 1.0].repeat(recipe.samples as usize) } else { vec![1.0] };
            let clear: Vec<u8> = if k < recipe.targets.len() { vec![0; step] } else { cleared.iter().flat_map(|f| f.to_le_bytes()).collect() };
            for (i, (x, y)) in a.chunks_exact(step).zip(b.chunks_exact(step)).enumerate() {
                texels += 1;
                drawn += usize::from(y != clear.as_slice());
                let same = x == y || (real && words(x).zip(words(y)).all(|(p, q)| p == q || (nan(p) && nan(q))));
                if same {
                    continue;
                }
                count += 1;
                apart = match (real, apart) {
                    (true, Some(most)) => words(x).zip(words(y)).try_fold(most, |most, (p, q)| {
                        let near = (p ^ q) >> 31 == 0 && !nan(p) && !nan(q);
                        near.then(|| most.max(p.abs_diff(q)))
                    }),
                    _ => None,
                };
                if lines.len() < limit {
                    let hex = |t: &[u8]| t.chunks(4.min(step)).map(|c| c.iter().rev().map(|b| format!("{b:02x}")).collect::<String>()).collect::<Vec<_>>().join(" ");
                    let place = if k < recipe.targets.len() { format!("target {k} ({target})") } else { "depth".to_string() };
                    lines.push(format!("  {place} at {},{}: ours {}, the PC compiler's {}", i as u32 % SIDE, i as u32 / SIDE, hex(x), hex(y)));
                }
            }
        }
        let (mut stored, mut strayed, mut failed_expectations) = (0usize, 0usize, 0usize);
        for (k, &(binding, _, _)) in SLOTS.iter().enumerate().filter(|(_, s)| s.2) {
            let ours = unsafe { std::slice::from_raw_parts((BASE + k as u64 * SPAN) as *const u8, BYTES) };
            let pc = unsafe { std::slice::from_raw_parts(self.buffers[k].mapped, BYTES) };
            for &(_, word, expected) in recipe.expected_uav.iter().filter(|e| e.0 == (binding - 32) as usize) {
                let offset = 4 * word;
                let a = u32::from_le_bytes(ours[offset..offset + 4].try_into().unwrap());
                let b = u32::from_le_bytes(pc[offset..offset + 4].try_into().unwrap());
                if a != expected || b != expected {
                    failed_expectations += 1;
                    if lines.len() < limit {
                        lines.push(format!("  u{} word {word}: expected {expected:08x}, ours {a:08x}, the PC compiler's {b:08x}", binding - 32));
                    }
                }
            }
            for (i, (a, b)) in words(ours).zip(words(pc)).enumerate() {
                stored += usize::from(b != 0);
                if a == b || (nan(a) && nan(b)) {
                    continue;
                }
                strayed += 1;
                if lines.len() < limit {
                    lines.push(format!("  u{} word {i}: ours {a:08x}, the PC compiler's {b:08x}", binding - 32));
                }
            }
        }
        let kept = if stored > 0 { format!(", {stored} words stored") } else { String::new() };
        if count == 0 && strayed == 0 && failed_expectations == 0 && drawn == 0 && stored == 0 {
            (false, "NOT RUN: the PC compiler's shaders drew nothing".into())
        } else if count == 0 && strayed == 0 && failed_expectations == 0 {
            (true, format!("same ({drawn} of {texels} texels drawn{kept})"))
        } else {
            let close = apart.filter(|_| strayed == 0 && failed_expectations == 0).map_or(String::new(), |most| format!(", every one a float at most {most} steps from the other"));
            let memory = if strayed > 0 { format!(", and in {strayed} words of memory") } else { String::new() };
            let expected = if failed_expectations > 0 { format!(", {failed_expectations} failed UAV expectations") } else { String::new() };
            (false, format!("DIFFERS in {count} texels of {drawn} drawn{close}{memory}{expected}{kept}\n{}", lines.join("\n")))
        }
    }
}

fn interpreted(code: &[u8], options: &ShaderOptions, push: &[u32; 64]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
    let program = Program::new(code, options.wave64).map(|p| p.starting(options.float_mode).with_vgprs(options.vgprs)).map_err(|e| e.to_string())?;
    let io = ComputeIo { rsrc2: options.compute_rsrc2, threads: options.workgroup_size };
    let mut shadow = Shadow::new(|addr: u64, out: &mut [u8]| {
        let inside = (0..SLOTS.len() as u64).any(|k| addr >= BASE + k * SPAN && addr + out.len() as u64 <= BASE + k * SPAN + BYTES as u64)
            || (addr >= TABLES && addr + out.len() as u64 <= TABLES + 8 * TABLE_BYTES as u64);
        if inside {
            unsafe { std::ptr::copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), out.len()) };
        }
        inside
    });
    let ran = dispatch::Dispatch::new(&program, &io, push).run(GROUPS, &mut shadow, 1 << 22);
    if let Some(stuck) = ran.stuck {
        return Err(format!("group {:?} wave {}: {}", stuck.group, stuck.wave, stuck.trap));
    }
    Ok((0..SLOTS.len() as u64)
        .map(|k| {
            let mut bytes = unsafe { std::slice::from_raw_parts((BASE + k * SPAN) as *const u8, BYTES) }.to_vec();
            let mut unsure = vec![0u8; BYTES];
            for (&page, written) in shadow.written.iter().filter(|(page, _)| **page >= BASE + k * SPAN && **page < BASE + k * SPAN + BYTES as u64) {
                let from = (page - BASE - k * SPAN) as usize;
                for at in (0..PAGE).filter(|&at| written.has(at)) {
                    bytes[from + at] = written.bytes[at];
                    unsure[from + at] = written.taint[at];
                }
            }
            (bytes, unsure)
        })
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelWord {
    Same,
    Near,
    Unknown,
    Different,
}

fn word_taint(bytes: &[u8], word: usize) -> u8 {
    bytes[4 * word..4 * word + 4].iter().fold(0, |all, &t| all | t)
}

fn model_word(model: u32, card: u32, taint: u8) -> ModelWord {
    // The interpreter can leave placeholder bits for an image sample or a
    // value derived from it. Even an exact bit match is not evidence there.
    if taint & OPAQUE != 0 {
        ModelWord::Unknown
    } else if model == card || (nan(model) && nan(card)) {
        ModelWord::Same
    } else if taint & APPROX != 0 && (model ^ card) >> 31 == 0 && model.abs_diff(card) <= 2 {
        ModelWord::Near
    } else {
        ModelWord::Different
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(root) = args.first() else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| (p.join("shader.spv").exists() && p.join("abi.txt").exists()) || p.join("draw.txt").exists())
        .filter(|p| {
            let name = p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            args.len() == 1 || args[1..].iter().any(|n| name == *n || name.split_once('_').is_some_and(|(_, test)| test == n))
        })
        .collect();
    dirs.sort();
    if dirs.is_empty() {
        eprintln!("nothing cooked under {root}: cook the tests first");
        std::process::exit(2);
    }

    let ctx = VkContext::global().expect("Vulkan");
    let host = ctx.host().generation().unwrap_or(HostGfx::Gfx12);
    let runner = Runner::new(ctx).expect("harness runner");
    runner.declare((4 << 20, 1 << 37)).expect("the driver maps memory at chosen addresses (VK_DRIVER_FILES of the patched Mesa)");
    let start: Vec<Vec<u8>> = (0..SLOTS.len()).map(fill).collect();
    let mut runs: Vec<(u64, Vec<u8>)> = start.iter().enumerate().map(|(k, bytes)| (BASE + k as u64 * SPAN, bytes.clone())).collect();
    runs.push((TABLES, vec![0; 9 * TABLE_BYTES]));
    runner.place(&runs).expect("the buffers at their addresses");
    let buffers: Vec<VkBufferAlloc> = (0..SLOTS.len()).map(|_| runner.bound_buffer(BYTES).expect("a buffer")).collect();

    let scene = dirs.iter().any(|d| d.join("draw.txt").exists()).then(|| Scene::new(ctx, &runner));
    let mip_input = dirs.iter().any(|d| samples_mips(d)).then(|| {
        let mut bytes = Vec::new();
        for (side, colour) in [(32, 10.0_f32), (16, 20.0), (8, 30.0)] {
            for _ in 0..4 * side * side {
                bytes.extend_from_slice(&colour.to_le_bytes());
            }
        }
        let image = runner.texture(NativeImageDesc::tex2d(2, 32, 32, 3), &bytes).expect("a compute mip texture");
        let nearest = SamplerDesc { mag_filter: 0, min_filter: 0, mipmap_mode: 0, address_u: 2, address_v: 2, ..SamplerDesc::default() };
        (image, ctx.descriptors().sampler_ssharp(&nearest).expect("a compute sampler"))
    });
    debug_assert!(scene.as_ref().is_none_or(|s| s.textures.len() == TEXTURES && s.samplers.len() == SAMPLERS));
    let (mut same, mut differ, mut failed) = (0, 0, 0);
    let (mut followed, mut partial, mut strayed) = (0, 0, 0);
    for dir in &dirs {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        if let Some(scene) = scene.as_ref().filter(|_| dir.join("draw.txt").exists()) {
            for (k, bytes) in start.iter().enumerate() {
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (BASE + k as u64 * SPAN) as *mut u8, BYTES) };
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffers[k].mapped, BYTES) };
            }
            let (passed, verdict) = Draws { runner: &runner, host, scene, buffers: &buffers }.check(dir, &name);
            println!("{name}: {verdict}");
            match (passed, verdict.starts_with("NOT RUN")) {
                (true, _) => same += 1,
                (false, true) => failed += 1,
                (false, false) => differ += 1,
            }
            continue;
        }
        let Some(stage) = stages(dir).into_iter().next() else {
            println!("{name}: NOT RUN: no compute program in the cooked pipeline");
            failed += 1;
            continue;
        };
        let mut options = stage.options.clone();
        options.target.gfx = host;
        ctx.host().shader_facts.apply(&mut options.target);
        options.target.native_mix_f16 = ctx.host().native_mix_f16;
        options.target.compute_derivative_groups = ctx.extensions.compute_derivative_groups;
        let lanes = if options.wave64 { 64 } else { 32 };
        let threads = options.workgroup_size.iter().product::<u32>();

        for (k, bytes) in start.iter().enumerate() {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (BASE + k as u64 * SPAN) as *mut u8, BYTES) };
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffers[k].mapped, BYTES) };
        }
        let mut push = [0u32; 64];
        for (slot, at) in layout(dir) {
            if slot < SLOTS.len() && at + 1 < 32 {
                let va = BASE + slot as u64 * SPAN;
                push[at] = va as u32;
                push[at + 1] = (va >> 32) as u32;
            }
        }
        let mut images = Vec::new();
        let mut views: Vec<(u32, bool, VkBufferView)> = Vec::new();
        let mut sampled = Vec::new();
        let mips = samples_mips(dir);
        let mut refused = None;
        for (kind, register, at, offset) in ranges(dir) {
            if at >= 32 {
                refused = Some(format!("a table of {kind} at user dword {at}"));
                break;
            }
            let input = mip_input.as_ref().filter(|_| mips).and_then(|(image, (sampler, sharp))| match (kind.as_str(), register) {
                ("SRV", 2) => {
                    let view = image.default_view;
                    let sharp = host.title_tsharp(ctx.descriptors().sampled_image_tsharp(view, SAMPLED));
                    Some((18, Held::Image(view), sharp.to_vec()))
                }
                ("SAMPLER", 0) => Some((48, Held::Sampler(*sampler), sharp.to_vec())),
                _ => None,
            });
            if let Some((binding, held, sharp)) = input
                && at < 32 && offset <= 64 - sharp.len()
            {
                let table = TABLES + 256 * at as u64;
                unsafe { std::ptr::copy_nonoverlapping(sharp.as_ptr(), (table as usize + 4 * offset) as *mut u32, sharp.len()) };
                push[at] = table as u32;
                sampled.push(Seen { binding, held });
                continue;
            }
            let read = TYPED_READ.iter().find(|t| kind == "SRV" && t.0 == register);
            let typed = TYPED_WRITTEN.iter().position(|t| kind == "UAV" && t.0 == register);
            if read.is_some() || typed.is_some() {
                let (slot, from, bytes, format, dxgi, element, storage) = match (read, typed) {
                    (Some(&(_, slot, format, dxgi, element)), _) => (slot, 0, BYTES, format, dxgi, element, false),
                    (None, Some(k)) => (TYPED_SLOT, k * TYPED_PIECE, TYPED_PIECE, TYPED_WRITTEN[k].1, TYPED_WRITTEN[k].2, TYPED_WRITTEN[k].3, true),
                    (None, None) => unreachable!(),
                };
                let table = TABLES + 256 * at as u64;
                let va = BASE + (slot * SPAN as usize + from) as u64;
                let words = encode_typed_buffer_vsharp(va, bytes as u32 / element, element, dxgi, DEFAULT_MAPPING);
                unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), (table as usize + 4 * offset) as *mut u32, 4) };
                push[at] = table as u32;
                match runner.texel_view(&buffers[slot], format, from as u64, bytes as u64) {
                    Ok(view) => views.push(((if storage { 32 } else { 16 }) + register as u32, storage, view)),
                    Err(why) => {
                        refused = Some(format!("the PC compiler's view of {kind} {register}: {why}"));
                        break;
                    }
                }
                continue;
            }
            if kind != "UAV" {
                refused = Some(format!("a table of {kind} at user dword {at}"));
                break;
            }
            match writable(&runner, register) {
                Ok(image) => {
                    let view = image.typed.map_or_else(|| image.ours.storage_view(0, 0).map_err(|e| e.to_string()), Ok);
                    let Ok(view) = view else {
                        refused = Some(format!("no storage view of u{register}"));
                        images.push(image);
                        break;
                    };
                    let table = TABLES + 256 * at as u64;
                    let words = host.title_tsharp(ctx.descriptors().storage_image_tsharp(view, VK_IMAGE_LAYOUT_GENERAL));
                    let pc = ctx.descriptors().storage_image_tsharp(image.view, VK_IMAGE_LAYOUT_GENERAL);
                    let base = |t: [u32; 8]| (u64::from(t[0]) << 8) | (u64::from(t[1] & 0xff) << 40);
                    println!(
                        "{name}: u{register} ours at {:#x}, the PC compiler's at {:#x}, {:#x} bytes each",
                        base(words),
                        base(pc),
                        image.ours.memory_size
                    );
                    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), (table as usize + 4 * offset) as *mut u32, 8) };
                    push[at] = table as u32;
                    images.push(image);
                }
                Err(why) => {
                    refused = Some(why);
                    break;
                }
            }
        }
        if let Some(why) = refused {
            println!("{name}: NOT RUN: {why}");
            failed += 1;
            images.into_iter().for_each(|i| i.release(ctx));
            views.into_iter().for_each(|t| runner.destroy_texel_view(t.2));
            continue;
        }
        let mut seen: Vec<Seen> = SLOTS
            .iter()
            .zip(&buffers)
            .map(|(&(binding, uniform, _), buffer)| Seen { binding, held: if uniform { Held::Uniform(buffer) } else { Held::Storage(buffer) } })
            .collect();
        seen.extend(images.iter().map(|i| Seen { binding: 32 + i.register as u32, held: Held::Written(i.view) }));
        seen.extend(views.iter().map(|&(binding, storage, view)| Seen { binding, held: if storage { Held::WrittenTexels(view) } else { Held::Texels(view) } }));
        seen.extend(sampled);
        let reference = interpreted(&stage.code, &options, &push);
        let ours = translate_gfx10_to_spirv(&stage.code, &options)
            .map_err(|e| format!("our translation refused it: {e}"))
            .inspect(|compiled| {
                if let Ok(to) = std::env::var("CONSOLE_SPIRV") {
                    let bytes: Vec<u8> = compiled.words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let _ = std::fs::write(Path::new(&to).join(format!("{name}.spv")), bytes);
                }
            })
            .and_then(|compiled| runner.pipeline(&compiled.words, options.wave64).map_err(|e| format!("our translation did not build: {e}")))
            .and_then(|pipeline| {
                let ran = runner.dispatch_title(pipeline, &push, GROUPS).map_err(|e| format!("our translation did not run: {e}"));
                runner.destroy(pipeline);
                ran
            });
        let spirv: Vec<u32> = words(&std::fs::read(dir.join("shader.spv")).unwrap_or_default()).collect();
        let theirs = runner.native(&spirv, lanes, &seen).map_err(|e| format!("the PC compiler's shader did not build: {e}")).and_then(|native| {
            let ran = runner.dispatch_native(&native, &seen, GROUPS).map_err(|e| format!("the PC compiler's shader did not run: {e}"));
            runner.destroy_native(native);
            ran
        });
        drop(seen);
        type Pictures = Result<(Vec<u8>, Vec<u8>), String>;
        let pictures: Vec<(usize, Pictures)> = images
            .iter()
            .map(|i| (i.register, runner.read_image(&i.ours).and_then(|a| runner.read_image(&i.theirs).map(|b| (a, b))).map_err(|e| e.to_string())))
            .collect();
        images.into_iter().for_each(|i| i.release(ctx));
        views.into_iter().for_each(|t| runner.destroy_texel_view(t.2));
        if let Err(why) = ours.and(theirs) {
            println!("{name}: NOT RUN: {why}");
            failed += 1;
            continue;
        }

        let mut lines = Vec::new();
        let mut count = 0;
        let mut left = 0;
        let loose = dir.join("loose").exists();
        for (k, &(binding, _, written)) in SLOTS.iter().enumerate() {
            if !written {
                continue;
            }
            let console = unsafe { std::slice::from_raw_parts((BASE + k as u64 * SPAN) as *const u8, BYTES) };
            let pc = unsafe { std::slice::from_raw_parts(buffers[k].mapped, BYTES) };
            let model = reference.as_ref().ok().filter(|_| loose).map(|after| &after[k]);
            let asked = std::env::var("CONSOLE_WORDS").unwrap_or_default();
            let slot = format!("u{}", binding - 32);
            for i in asked.split(',').filter_map(|w| w.split_once(':')).filter(|(s, _)| *s == slot).filter_map(|(_, i)| i.parse::<usize>().ok()) {
                let at = |m: &[u8]| u32::from_le_bytes(m[4 * i..4 * i + 4].try_into().unwrap());
                let interpreted = reference.as_ref().ok().map_or("stopped".into(), |after| format!("{:08x}", at(&after[k].0)));
                println!("{name}: {slot} word {i}: ours {:08x}, the PC compiler's {:08x}, the interpreter {interpreted}", at(console), at(pc));
            }
            for (i, (a, b)) in words(console).zip(words(pc)).enumerate() {
                if a == b || (nan(a) && nan(b)) {
                    continue;
                }
                let model_agrees = model.is_some_and(|(bytes, taint)| {
                    let value = u32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap());
                    model_word(value, a, word_taint(taint, i)) == ModelWord::Same
                });
                if model_agrees {
                    left += 1;
                    continue;
                }
                count += 1;
                if lines.len() < std::env::var("CONSOLE_LINES").ok().and_then(|n| n.parse().ok()).unwrap_or(8) {
                    lines.push(format!("  u{} word {i} (thread {}): ours {a:08x}, the PC compiler's {b:08x}", binding - 32, i as u32 % (threads * GROUPS.iter().product::<u32>()).max(1)));
                }
            }
        }
        let mut wrote = SLOTS
            .iter()
            .enumerate()
            .filter(|(_, s)| s.2)
            .map(|(k, _)| words(unsafe { std::slice::from_raw_parts(buffers[k].mapped, BYTES) }).filter(|&w| w != 0).count())
            .sum::<usize>();
        for (register, read) in &pictures {
            let (ours, theirs) = match read {
                Ok(both) => both,
                Err(why) => {
                    lines.push(format!("  u{register}: not read back: {why}"));
                    count += 1;
                    continue;
                }
            };
            let start = texels(16 + *register as u32, theirs.len(), false);
            wrote += words(theirs).zip(words(&start)).filter(|(a, b)| a != b).count();
            for (i, (a, b)) in words(ours).zip(words(theirs)).enumerate() {
                if a == b {
                    continue;
                }
                count += 1;
                if lines.len() < std::env::var("CONSOLE_LINES").ok().and_then(|n| n.parse().ok()).unwrap_or(8) {
                    lines.push(format!("  u{register} image word {i}: ours {a:08x}, the PC compiler's {b:08x}"));
                }
            }
        }
        if count == 0 && wrote == 0 {
            println!("{name}: NOT RUN: the shader left nothing in its buffers");
            failed += 1;
        } else if count == 0 {
            println!("{name}: same ({wrote} words written)");
            same += 1;
        } else {
            println!("{name}: DIFFERS in {count} words of {wrote} written");
            for line in lines {
                println!("{line}");
            }
            differ += 1;
        }
        if left > 0 {
            println!("  {left} words where the PC compiler's code differs and the interpreter of the console's code gives ours: built without IEEE strictness, the two compilers may differ in the sign of zero, legacy multiplies and order");
        }
        match reference {
            Err(why) => {
                println!("  the interpreter stopped: {why}");
                strayed += 1;
            }
            Ok(after) => {
                let mut lines = Vec::new();
                let (mut count, mut near, mut unknown) = (0, 0, 0);
                for (k, &(binding, _, written)) in SLOTS.iter().enumerate() {
                    if !written {
                        continue;
                    }
                    let console = unsafe { std::slice::from_raw_parts((BASE + k as u64 * SPAN) as *const u8, BYTES) };
                    for (i, (a, b)) in words(&after[k].0).zip(words(console)).enumerate() {
                        match model_word(a, b, word_taint(&after[k].1, i)) {
                            ModelWord::Same => continue,
                            ModelWord::Unknown => { unknown += 1; continue; }
                            ModelWord::Near => { near += 1; continue; }
                            ModelWord::Different => {}
                        }
                        count += 1;
                        if lines.len() < std::env::var("CONSOLE_LINES").ok().and_then(|n| n.parse().ok()).unwrap_or(8) {
                            lines.push(format!("  u{} word {i}: the interpreter {a:08x}, our translation on the card {b:08x}", binding - 32));
                        }
                    }
                }
                if near + unknown > 0 {
                    println!("  the interpreter: {near} words within 2 ULPs where it only approximates (sqrt, rcp, rsq, exp, log), {unknown} it does not know");
                }
                if count == 0 {
                    if unknown == 0 {
                        followed += 1;
                    } else {
                        partial += 1;
                    }
                } else {
                    println!("  the interpreter DIFFERS from our translation in {count} words");
                    for line in lines {
                        println!("{line}");
                    }
                    strayed += 1;
                }
            }
        }
    }
    println!("{same} same, {differ} differ, {failed} not run; the interpreter agrees on {followed} dispatches, agrees only on known words in {partial}, and does not agree or stopped in {strayed}");
    if differ + failed + strayed > 0 {
        std::process::exit(1);
    }
}
