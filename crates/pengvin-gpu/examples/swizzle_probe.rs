use pengvin_formats::texture::{Desc, Dimension, Layout, Pipes, Swizzle};
use pengvin_gpu::vk::ffi::*;
use pengvin_gpu::vk::image::{NativeImage, NativeImageDesc, dxgi_format_info};
use pengvin_gpu::vk::retile::cmd_transition_image;
use pengvin_gpu::vk::{VkContext, VkError};

const USAGE: &str = "swizzle_probe
  console textures of SW_64KB_D and SW_256B_D at 16, 8 and (for contrast) 4 bytes an element, tiled on
  the CPU into memory the card's own image is bound at, read back through the image: whether the card
  reads the console's bytes as the CPU tiled them, every mip; a size with fewer mips than
  its full chain (1024x1024 with 9 of 11) asks whether a short chain's tail lies apart";

const MODES: [(u32, &str); 2] = [(10, "SW_64KB_D"), (2, "SW_256B_D")];
const FORMATS: [(u32, &str); 4] = [
    (98, "BC7_UNORM, 16 B blocks"),
    (2, "R32G32B32A32_FLOAT, 16 B"),
    (10, "R16G16B16A16_FLOAT, 8 B"),
    (28, "R8G8B8A8_UNORM, 4 B"),
];
const SIZES: [(u32, u32, u32); 18] = [
    (16, 16, 1),
    (32, 32, 1),
    (64, 32, 1),
    (128, 128, 1),
    (512, 128, 1),
    (64, 64, 1),
    (256, 256, 1),
    (512, 512, 1),
    (1024, 1024, 1),
    (1024, 512, 1),
    (300, 200, 1),
    (137, 91, 1),
    (256, 256, 9),
    (1024, 1024, 11),
    (1024, 1024, 9),
    (512, 512, 8),
    (256, 256, 7),
    (2048, 2048, 10),
];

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

fn probe(
    ctx: &'static VkContext,
    mode: u32,
    format: u32,
    (w, h, mips): (u32, u32, u32),
    seed: u64,
) -> Result<String, String> {
    let desc = NativeImageDesc::tex2d(format, w, h, mips);
    let f = dxgi_format_info(format).ok_or("no such format")?;
    let layout = Layout::for_gpu(
        &Desc {
            dimension: Dimension::Tex2d,
            width: w,
            height: h,
            depth: 1,
            mips,
            element_bytes: f.element_bytes,
            block: f.block_dim,
            samples: 1,
            swizzle: Swizzle(mode),
        },
        Pipes::SERIES_X,
        0,
    )
    .map_err(|e| format!("the console does not lay it out: {e:?}"))?;
    let n = f.element_bytes as usize;
    let mut tiled = vec![0u8; layout.size as usize];
    let mut linear = Vec::with_capacity(layout.mips.len());
    for (level, m) in layout.mips.iter().enumerate() {
        let row = m.width as usize * n;
        let rows = row * m.height as usize;
        let bytes = pattern(rows, seed * 64 + level as u64);
        layout
            .tile(&mut tiled, level as u32, 0, &bytes, row, rows)
            .map_err(|e| format!("the CPU does not tile mip {level}: {e:?}"))?;
        linear.push(bytes);
    }

    let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let room = (layout.size * 2 + (4 << 20)).next_multiple_of(1 << 16);
    let memory_type = ctx
        .find_memory_type(u32::MAX, host, 0)
        .ok_or("no host visible memory")?;
    let alloc = VkMemoryAllocateInfo {
        sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        pNext: std::ptr::null(),
        allocationSize: room,
        memoryTypeIndex: memory_type,
    };
    let mut memory = VK_NULL_HANDLE;
    VkError::check("vkAllocateMemory", unsafe {
        (ctx.dev.allocate_memory)(ctx.device, &alloc, std::ptr::null(), &mut memory)
    })
    .map_err(|e| format!("{e}"))?;
    let outcome = (|| {
        let mut mapped = std::ptr::null_mut();
        VkError::check("vkMapMemory", unsafe {
            (ctx.dev.map_memory)(ctx.device, memory, 0, room, 0, &mut mapped)
        })
        .map_err(|e| format!("{e}"))?;
        unsafe { std::ptr::copy_nonoverlapping(tiled.as_ptr(), mapped.cast::<u8>(), tiled.len()) };
        let image = NativeImage::create_bound(ctx, desc, memory, 0, room, memory_type)
            .map_err(|e| format!("no image bound there: {e}"))?;
        let back = ctx
            .create_buffer(
                linear.iter().map(Vec::len).sum::<usize>().max(16) as u64,
                VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                host,
                false,
            )
            .map_err(|e| format!("{e}"))?;
        let read = (|| {
            ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
                cmd_transition_image(
                    ctx,
                    cmd,
                    image.image,
                    VK_IMAGE_ASPECT_COLOR_BIT,
                    VK_IMAGE_LAYOUT_UNDEFINED,
                    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    VK_PIPELINE_STAGE_2_NONE,
                    VK_ACCESS_2_NONE,
                    VK_PIPELINE_STAGE_2_COPY_BIT,
                    VK_ACCESS_2_TRANSFER_READ_BIT,
                );
                let mut at = 0u64;
                let regions: Vec<VkBufferImageCopy2> = (0..linear.len() as u32)
                    .map(|level| {
                        let region = VkBufferImageCopy2 {
                            sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                            pNext: std::ptr::null(),
                            bufferOffset: at,
                            bufferRowLength: 0,
                            bufferImageHeight: 0,
                            imageSubresource: VkImageSubresourceLayers {
                                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                                mipLevel: level,
                                baseArrayLayer: 0,
                                layerCount: 1,
                            },
                            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
                            imageExtent: VkExtent3D {
                                width: (w >> level).max(1),
                                height: (h >> level).max(1),
                                depth: 1,
                            },
                        };
                        at += linear[level as usize].len() as u64;
                        region
                    })
                    .collect();
                let copy = VkCopyImageToBufferInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                    pNext: std::ptr::null(),
                    srcImage: image.image,
                    srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    dstBuffer: back.buffer,
                    regionCount: regions.len() as u32,
                    pRegions: regions.as_ptr(),
                };
                unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
                Ok(())
            })
            .map_err(|e| format!("the image does not read back: {e}"))?;
            let total = linear.iter().map(Vec::len).sum::<usize>();
            let got = unsafe { std::slice::from_raw_parts(back.mapped, total) };
            let mut at = 0;
            let mut parted = Vec::new();
            for (level, want) in linear.iter().enumerate() {
                let have = &got[at..at + want.len()];
                at += want.len();
                if let Some(first) = have.iter().zip(want).position(|(a, b)| a != b) {
                    let differ = have.iter().zip(want).filter(|(a, b)| a != b).count();
                    let e = first / n;
                    let wide = layout.mips[level].width as usize;
                    parted.push(format!(
                        "mip {level}: {differ} of {} bytes, the first at element ({},{})",
                        want.len(),
                        e % wide,
                        e / wide
                    ));
                }
            }
            Ok::<String, String>(if parted.is_empty() {
                "match".to_string()
            } else {
                parted.join("; ")
            })
        })();
        ctx.destroy_buffer_alloc(back);
        drop(image);
        read
    })();
    unsafe { (ctx.dev.free_memory)(ctx.device, memory, std::ptr::null()) };
    outcome
}

fn main() {
    if std::env::args().len() > 1 {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    let ctx = VkContext::global().unwrap_or_else(|e| {
        eprintln!("swizzle_probe: no card: {e}");
        std::process::exit(2);
    });
    let (mut seed, mut matched, mut differed) = (0u64, 0u32, 0u32);
    for (mode, mode_name) in MODES {
        for (format, format_name) in FORMATS {
            for size in SIZES {
                seed += 1;
                let what = format!(
                    "{mode_name} {format_name} {}x{} mips {}",
                    size.0, size.1, size.2
                );
                match probe(ctx, mode, format, size, seed) {
                    Ok(r) if r == "match" => {
                        matched += 1;
                        println!("match      {what}");
                    }
                    Ok(r) => {
                        differed += 1;
                        println!("DIFFER     {what}: {r}");
                    }
                    Err(why) => println!("not run    {what}: {why}"),
                }
            }
        }
    }
    println!("{matched} match, {differed} differ");
}
