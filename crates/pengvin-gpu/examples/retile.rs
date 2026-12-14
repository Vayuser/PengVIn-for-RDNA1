use pengvin_formats::texture::{Desc, Dimension, Layout, Pipes, Swizzle};
use pengvin_gpu::vk::VkContext;
use pengvin_gpu::vk::ffi::*;
use pengvin_gpu::vk::image::{NativeImage, NativeImageDesc, dxgi_format_info};
use pengvin_gpu::vk::retile::{GpuRetiler, RetileParams, cmd_transition_image};

const USAGE: &str = "retile [MODE...]
  the card's retile kernel against pengvin_formats::texture over a sweep of textures: a pattern
  tiled on the CPU, read
  by the kernel into an image, the image read back; every mip and layer that comes back different
    MODE    only these swizzle modes, by number";

const MODES: [&str; 28] = [
    "LINEAR", "256B_S", "256B_D", "256B_R", "4KB_Z", "4KB_S", "4KB_D", "4KB_R", "64KB_Z", "64KB_S",
    "64KB_D", "64KB_R", "VAR_Z", "VAR_S", "VAR_D", "VAR_R", "64KB_Z_T", "64KB_S_T", "64KB_D_T",
    "64KB_R_T", "4KB_Z_X", "4KB_S_X", "4KB_D_X", "4KB_R_X", "64KB_Z_X", "64KB_S_X", "64KB_D_X",
    "64KB_R_X",
];

struct Case {
    image: NativeImageDesc,
    swizzle: Swizzle,
    pipes: Pipes,
    xor: u32,
}

impl Case {
    fn name(&self) -> String {
        let i = &self.image;
        let kind = match i.image_type {
            VK_IMAGE_TYPE_1D => "1D",
            VK_IMAGE_TYPE_3D => "3D",
            _ => "2D",
        };
        let console = if self.pipes == Pipes::SERIES_S {
            "Series S"
        } else {
            "Series X"
        };
        format!(
            "{console} {kind} {}x{}x{} layers {} mips {} format {} {} base swizzle {:#x}",
            i.width,
            i.height,
            i.depth,
            i.array_layers,
            i.mip_levels,
            i.dxgi_format,
            MODES.get(self.swizzle.0 as usize).copied().unwrap_or("?"),
            self.xor
        )
    }
}

fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut out = vec![0u8; len];
    for chunk in out.chunks_mut(8) {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let v = state.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
        chunk.copy_from_slice(&v[..chunk.len()]);
    }
    out
}

fn sweep(only: &[u32]) -> Vec<Case> {
    let mut cases = Vec::new();
    let one_d = |format, width, mips| NativeImageDesc {
        image_type: VK_IMAGE_TYPE_1D,
        height: 1,
        ..NativeImageDesc::tex2d(format, width, 1, mips)
    };
    for mode in 0..28u32 {
        if !only.is_empty() && !only.contains(&mode) {
            continue;
        }
        let swizzle = Swizzle(mode);
        let xor_mode = swizzle.xor();
        let gpus: &[(Pipes, u32)] = if xor_mode {
            &[
                (Pipes::SERIES_X, 0),
                (Pipes::SERIES_S, 0),
                (Pipes::SERIES_X, 0x15),
            ]
        } else {
            &[(Pipes::SERIES_X, 0)]
        };
        for &(pipes, xor) in gpus {
            for format in [61u32, 54, 28, 10, 2, 71, 98] {
                let images = [
                    NativeImageDesc::tex2d(format, 137, 91, 8),
                    NativeImageDesc::tex2d_array(format, 64, 64, 7, 3),
                    NativeImageDesc::tex2d(format, 300, 200, 1),
                    NativeImageDesc::tex3d(format, 48, 36, 20, 4),
                    NativeImageDesc::tex3d(format, 33, 17, 9, 6),
                    one_d(format, 193, 4),
                ];
                for image in images {
                    cases.push(Case {
                        image,
                        swizzle,
                        pipes,
                        xor,
                    });
                }
            }
        }
    }
    cases
}

fn layout_of(case: &Case) -> Option<Layout> {
    let i = &case.image;
    let f = dxgi_format_info(i.dxgi_format)?;
    let three_d = i.image_type == VK_IMAGE_TYPE_3D;
    Layout::for_gpu(
        &Desc {
            dimension: match i.image_type {
                VK_IMAGE_TYPE_1D => Dimension::Tex1d,
                VK_IMAGE_TYPE_3D => Dimension::Tex3d,
                _ => Dimension::Tex2d,
            },
            width: i.width,
            height: i.height,
            depth: if three_d { i.depth } else { i.array_layers },
            mips: i.mip_levels,
            element_bytes: f.element_bytes,
            block: f.block_dim,
            samples: 1,
            swizzle: case.swizzle,
        },
        case.pipes,
        case.xor,
    )
    .ok()
}

fn run(
    ctx: &'static VkContext,
    retiler: &GpuRetiler,
    case: &Case,
    layout: &Layout,
    seed: u64,
) -> Result<(u32, Vec<String>), String> {
    let i = case.image;
    let f = dxgi_format_info(i.dxgi_format).ok_or("no such format")?;
    let three_d = i.image_type == VK_IMAGE_TYPE_3D;
    let layers = if three_d { 1 } else { i.array_layers };
    let n = f.element_bytes as usize;
    let mut tiled = vec![0u8; layout.size as usize];
    let mut expected = Vec::new();
    for mip in 0..i.mip_levels {
        let m = &layout.mips[mip as usize];
        let row = m.width as usize * n;
        let rows = row * m.height as usize;
        for layer in 0..layers {
            let linear = pattern(
                rows * m.depth as usize,
                seed ^ u64::from(mip) << 32 ^ u64::from(layer) << 16,
            );
            layout
                .tile(&mut tiled, mip, layer, &linear, row, rows)
                .map_err(|e| format!("the CPU does not tile it: {e:?}"))?;
            expected.push((mip, layer, linear));
        }
    }
    let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let source = ctx
        .create_buffer(
            tiled.len().max(16) as u64,
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            host,
            true,
        )
        .map_err(|e| format!("{e}"))?;
    unsafe { std::ptr::copy_nonoverlapping(tiled.as_ptr(), source.mapped, tiled.len()) };
    let longest = expected
        .iter()
        .map(|(_, _, v)| v.len())
        .max()
        .unwrap_or(16)
        .max(16);
    let back = ctx
        .create_buffer(
            longest as u64,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            host,
            false,
        )
        .map_err(|e| format!("{e}"))?;
    let outcome = (|| {
        let image = NativeImage::create(ctx, i).map_err(|e| format!("no image: {e}"))?;
        let compute = (
            VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
        );
        ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            let general = VK_IMAGE_LAYOUT_GENERAL;
            cmd_transition_image(
                ctx,
                cmd,
                image.image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_UNDEFINED,
                general,
                VK_PIPELINE_STAGE_2_NONE,
                VK_ACCESS_2_NONE,
                compute.0,
                compute.1,
            );
            for mip in 0..i.mip_levels {
                retiler.record_retile(
                    cmd,
                    source.device_address,
                    &image,
                    mip,
                    0,
                    layers,
                    RetileParams::from_layout(layout.clone()),
                )?;
            }
            let read = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
            cmd_transition_image(
                ctx,
                cmd,
                image.image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                general,
                read,
                compute.0,
                compute.1,
                VK_PIPELINE_STAGE_2_COPY_BIT,
                VK_ACCESS_2_TRANSFER_READ_BIT,
            );
            Ok(())
        })
        .map_err(|e| format!("the kernel does not run: {e}"))?;
        let mut differences = Vec::new();
        for (mip, layer, want) in &expected {
            let (width, height, depth) = image.mip_extent(*mip);
            ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
                let region = VkBufferImageCopy2 {
                    sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                    pNext: std::ptr::null(),
                    bufferOffset: 0,
                    bufferRowLength: 0,
                    bufferImageHeight: 0,
                    imageSubresource: VkImageSubresourceLayers {
                        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                        mipLevel: *mip,
                        baseArrayLayer: if three_d { 0 } else { *layer },
                        layerCount: 1,
                    },
                    imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
                    imageExtent: VkExtent3D {
                        width,
                        height,
                        depth,
                    },
                };
                let copy = VkCopyImageToBufferInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                    pNext: std::ptr::null(),
                    srcImage: image.image,
                    srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    dstBuffer: back.buffer,
                    regionCount: 1,
                    pRegions: &region,
                };
                unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
                Ok(())
            })
            .map_err(|e| format!("the image does not read back: {e}"))?;
            let got = unsafe { std::slice::from_raw_parts(back.mapped, want.len()) };
            if let Some(at) = got.iter().zip(want).position(|(a, b)| a != b) {
                let m = &layout.mips[*mip as usize];
                let element = at / n;
                let (x, y) = (
                    element % m.width as usize,
                    element / m.width as usize % m.height as usize,
                );
                let z = element / (m.width as usize * m.height as usize);
                differences.push(format!("mip {mip} layer {layer}: element ({x},{y},{z}) byte {} is {:#04x}, the CPU tiled {:#04x}", at % n, got[at], want[at]));
            }
        }
        Ok((expected.len() as u32, differences))
    })();
    ctx.destroy_buffer_alloc(back);
    ctx.destroy_buffer_alloc(source);
    outcome
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let only: Option<Vec<u32>> = args.iter().map(|a| a.parse().ok()).collect();
    let Some(only) = only else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    let ctx = VkContext::global().unwrap_or_else(|e| {
        eprintln!("retile: no card: {e}");
        std::process::exit(2);
    });
    let retiler = GpuRetiler::new(ctx).unwrap_or_else(|e| {
        eprintln!("retile: no kernel: {e}");
        std::process::exit(2);
    });
    let (mut textures, mut same, mut subresources, mut unlaid) = (0u32, 0u32, 0u32, 0u32);
    let mut failed = Vec::new();
    let mut untaken = std::collections::BTreeMap::<String, (u32, String)>::new();
    for (index, case) in sweep(&only).iter().enumerate() {
        let Some(layout) = layout_of(case) else {
            unlaid += 1;
            continue;
        };
        textures += 1;
        match run(ctx, &retiler, case, &layout, index as u64) {
            Ok((count, differences)) if differences.is_empty() => {
                same += 1;
                subresources += count;
            }
            Ok((_, differences)) => failed.push((case.name(), differences)),
            Err(why) => {
                let entry = untaken.entry(why).or_insert_with(|| (0, case.name()));
                entry.0 += 1;
            }
        }
    }
    let skipped: u32 = untaken.values().map(|u| u.0).sum();
    println!(
        "{textures} textures on the card ({unlaid} more the console does not lay out): {same} read back as the CPU tiled them ({subresources} mips and layers), {} differ, {skipped} did not run",
        failed.len()
    );
    for (why, (count, first)) in &untaken {
        println!("\ndid not run, {count} textures: {why}\n  first: {first}");
    }
    for (name, differences) in &failed {
        println!("\n{name}");
        for d in differences.iter().take(4) {
            println!("  {d}");
        }
    }
    std::process::exit(i32::from(!failed.is_empty()));
}
