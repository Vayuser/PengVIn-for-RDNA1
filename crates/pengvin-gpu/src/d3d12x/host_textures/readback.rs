//! Plain layout: the level's rows of elements with no padding; block formats keep their blocks (BC1 8, BC3/BC7 16 bytes per 4x4 texels).
//! Blocks until the card copied the level: callers must hold no lane's submit lock and no [`super::send::Recorded`] whose ops show the texture.

use std::fmt;

use super::{HostTexture, HostTextures, Model, READ_BYTES, READ_WAITS, READS, Shown};
use crate::d3d12x::sync;
use crate::vk::VkError;
use crate::vk::ffi::*;
use crate::vk::image::{FormatInfo, NativeImageDesc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plain {
    pub layout: PlainLayout,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlainLayout {
    pub mip: u32,
    pub slice: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub element_bytes: u32,
    pub block: u32,
    pub row_pitch: u64,
    pub rows: u32,
    pub slice_pitch: u64,
    pub size: u64,
}

#[derive(Debug)]
pub enum ReadError {
    NotShown { handle: u64 },
    Unsent { texture: u64 },
    NotHeld { level: u32, first: u32, levels: u32 },
    NoSlice { slice: u32, slices: u32 },
    Format { dxgi: u32, why: &'static str },
    Card(VkError),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::NotShown { handle } => write!(f, "handle {handle:#x} shows no texture"),
            ReadError::Unsent { texture } => {
                write!(f, "texture {texture}: its show is not recorded")
            }
            ReadError::NotHeld {
                level,
                first,
                levels,
            } => write!(
                f,
                "title level {level} is not held: the texture holds {levels} levels from {first}"
            ),
            ReadError::NoSlice { slice, slices } => {
                write!(f, "slice {slice} of a texture of {slices}")
            }
            ReadError::Format { dxgi, why } => write!(f, "format {dxgi}: {why}"),
            ReadError::Card(why) => write!(f, "the card: {why}"),
        }
    }
}

impl std::error::Error for ReadError {}

impl From<VkError> for ReadError {
    fn from(why: VkError) -> Self {
        ReadError::Card(why)
    }
}

pub fn plain(
    desc: &NativeImageDesc,
    info: &FormatInfo,
    usage: VkFlags,
    first: u32,
    level: u32,
    slice: u32,
) -> Result<PlainLayout, ReadError> {
    let refuse = |why| {
        Err(ReadError::Format {
            dxgi: desc.dxgi_format,
            why,
        })
    };
    if info.is_depth_stencil() {
        return refuse("a depth or stencil format: a plain image per aspect, not one");
    }
    if desc.samples > VK_SAMPLE_COUNT_1_BIT {
        return refuse("multisampled");
    }
    if info.element_bytes == 0 || info.block_dim == 0 {
        return refuse("no element size");
    }
    if usage & VK_IMAGE_USAGE_TRANSFER_SRC_BIT == 0 {
        return refuse("the image is no transfer source");
    }
    let levels = desc.mip_levels.max(1);
    let Some(mip) = level.checked_sub(first).filter(|&m| m < levels) else {
        return Err(ReadError::NotHeld {
            level,
            first,
            levels,
        });
    };
    let slices = if desc.image_type == VK_IMAGE_TYPE_3D {
        1
    } else {
        desc.array_layers.max(1)
    };
    if slice >= slices {
        return Err(ReadError::NoSlice { slice, slices });
    }
    let (width, height, depth) = desc.mip_extent(mip);
    let (columns, rows, _) = desc.mip_element_extent(mip, info.block_dim);
    let row_pitch = u64::from(columns) * u64::from(info.element_bytes);
    let slice_pitch = row_pitch * u64::from(rows);
    Ok(PlainLayout {
        mip,
        slice,
        width,
        height,
        depth,
        element_bytes: info.element_bytes,
        block: info.block_dim,
        row_pitch,
        rows,
        slice_pitch,
        size: slice_pitch * u64::from(depth),
    })
}

fn refused() -> VkError {
    VkError::Unsupported("the card refused the texture's image".into())
}

impl HostTextures {
    pub fn read_shown(
        &self,
        model: &Model,
        handle: u64,
        level: u32,
        slice: u32,
    ) -> Result<Plain, ReadError> {
        let (_, texture) = model.shown(handle).ok_or(ReadError::NotShown { handle })?;
        self.read_level(&texture, level, slice)
    }

    pub fn read_level(
        &self,
        texture: &HostTexture,
        level: u32,
        slice: u32,
    ) -> Result<Plain, ReadError> {
        let image = texture.image().ok_or_else(refused)?;
        let layout = plain(
            &image.desc,
            &image.format_info,
            image.effective_usage,
            texture.first(),
            level,
            slice,
        )?;
        if texture.shown() == Shown::Recorded {
            self.count(READ_WAITS, 1);
        }
        // Submitted is enough: the lanes' points below cover the submission (the show need not be
        // made, which waits for them too).
        if !matches!(self.wait_shown(texture), Shown::Submitted | Shown::Made) {
            return Err(ReadError::Unsent {
                texture: texture.id(),
            });
        }
        if self.title_lanes {
            let points = sync::lane_points().map_err(|r| VkError::Vulkan("lane points", r))?;
            for (semaphore, value) in points {
                self.ctx
                    .wait_card(semaphore, value)
                    .map_err(|r| VkError::Vulkan("vkWaitSemaphores(lane)", r))?;
            }
        }
        let bytes = self.copied(texture, &layout)?;
        self.count(READS, 1);
        self.count(READ_BYTES, layout.size);
        Ok(Plain { layout, bytes })
    }

    fn copied(&self, texture: &HostTexture, layout: &PlainLayout) -> Result<Vec<u8>, VkError> {
        let ctx = self.ctx;
        let image = texture.image().ok_or_else(refused)?;
        let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        let buffer =
            ctx.create_buffer(layout.size, VK_BUFFER_USAGE_TRANSFER_DST_BIT, host, false)?;
        if buffer.mapped.is_null() {
            ctx.destroy_buffer_alloc(buffer);
            return Err(VkError::Unsupported("a readback buffer not mapped".into()));
        }
        let region = VkBufferImageCopy2 {
            sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
            pNext: std::ptr::null(),
            bufferOffset: 0,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                mipLevel: layout.mip,
                baseArrayLayer: layout.slice,
                layerCount: 1,
            },
            imageOffset: VkOffset3D::default(),
            imageExtent: VkExtent3D {
                width: layout.width,
                height: layout.height,
                depth: layout.depth,
            },
        };
        let done = ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            barrier(
                self,
                cmd,
                (
                    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    VK_ACCESS_2_MEMORY_WRITE_BIT,
                ),
                (VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_READ_BIT),
            );
            let copy = VkCopyImageToBufferInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                pNext: std::ptr::null(),
                srcImage: image.image,
                // A texture's images stay in the general layout once a submission gave it one
                // (`send`), and a texture whose show is submitted was given it.
                srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
                dstBuffer: buffer.buffer,
                regionCount: 1,
                pRegions: &region,
            };
            // SAFETY: the image is live (the caller holds its texture) and the buffer is ours.
            unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
            barrier(
                self,
                cmd,
                (VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT),
                (VK_PIPELINE_STAGE_2_HOST_BIT, VK_ACCESS_2_HOST_READ_BIT),
            );
            Ok(())
        });
        let bytes = done.map(|()| {
            // SAFETY: the mapped buffer of `layout.size` bytes, written by the copy the card has
            // finished (`submit_one_shot` waits for it).
            unsafe { std::slice::from_raw_parts(buffer.mapped, layout.size as usize) }.to_vec()
        });
        ctx.destroy_buffer_alloc(buffer);
        bytes
    }
}

fn barrier(
    owner: &HostTextures,
    cmd: VkCommandBuffer,
    before: (VkFlags64, VkFlags64),
    after: (VkFlags64, VkFlags64),
) {
    let barrier = VkMemoryBarrier2 {
        sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        pNext: std::ptr::null(),
        srcStageMask: before.0,
        srcAccessMask: before.1,
        dstStageMask: after.0,
        dstAccessMask: after.1,
    };
    let dep = VkDependencyInfo {
        sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        pNext: std::ptr::null(),
        dependencyFlags: 0,
        memoryBarrierCount: 1,
        pMemoryBarriers: &barrier,
        bufferMemoryBarrierCount: 0,
        pBufferMemoryBarriers: std::ptr::null(),
        imageMemoryBarrierCount: 0,
        pImageMemoryBarriers: std::ptr::null(),
    };
    // SAFETY: a barrier with no resource in it.
    unsafe { (owner.ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
}

#[cfg(test)]
mod tests {
    use pengvin_formats::texture::{Desc, Dimension, Layout, Pipes, Swizzle};

    use super::*;
    use crate::vk::image::dxgi_format_info;

    const FORMATS: [(&str, u32, u32, u32); 4] = [
        ("BC1", 71, 8, 4),
        ("BC3", 77, 16, 4),
        ("BC7", 98, 16, 4),
        ("RGBA8", 28, 4, 1),
    ];

    fn info(dxgi: u32) -> FormatInfo {
        dxgi_format_info(dxgi).expect("a known format")
    }

    fn read(desc: &NativeImageDesc, first: u32, level: u32, slice: u32) -> PlainLayout {
        plain(
            desc,
            &info(desc.dxgi_format),
            desc.usage,
            first,
            level,
            slice,
        )
        .expect("a level held")
    }

    #[test]
    fn a_level_is_its_rows_of_elements_one_after_the_other() {
        for (name, dxgi, element_bytes, block) in FORMATS {
            for side in [64u32, 256] {
                let levels = 32 - side.leading_zeros();
                let desc = NativeImageDesc::tex2d(dxgi, side, side, levels);
                // The console layout's measure of each level in elements: another computation.
                let console = Layout::for_gpu(
                    &Desc {
                        dimension: Dimension::Tex2d,
                        width: side,
                        height: side,
                        depth: 1,
                        mips: levels,
                        element_bytes,
                        block,
                        samples: 1,
                        swizzle: Swizzle::SW_64KB_S,
                    },
                    Pipes::SERIES_X,
                    0,
                )
                .expect("a console layout");
                for level in 0..levels {
                    let p = read(&desc, 0, level, 0);
                    let m = &console.mips[level as usize];
                    let row = u64::from(m.width * element_bytes);
                    assert_eq!(
                        (p.row_pitch, p.rows, p.size),
                        (row, m.height, row * u64::from(m.height)),
                        "{name} {side}x{side} level {level}"
                    );
                    assert_eq!(p.slice_pitch, p.size);
                    let texels = (side >> level).max(1);
                    assert_eq!((p.width, p.height, p.depth), (texels, texels, 1));
                    assert_eq!(
                        (p.mip, p.element_bytes, p.block),
                        (level, element_bytes, block)
                    );
                }
            }
        }
        let bc1 = NativeImageDesc::tex2d(71, 64, 64, 7);
        assert_eq!(
            (read(&bc1, 0, 0, 0).row_pitch, read(&bc1, 0, 0, 0).size),
            (128, 2048)
        );
        assert_eq!(
            (read(&bc1, 0, 6, 0).row_pitch, read(&bc1, 0, 6, 0).size),
            (8, 8)
        );
        let rgba = NativeImageDesc::tex2d(28, 256, 256, 9);
        assert_eq!(read(&rgba, 0, 0, 0).row_pitch, 1024);
        assert_eq!(read(&rgba, 0, 8, 0).size, 4);
    }

    #[test]
    fn a_block_compressed_level_rounds_up_to_whole_blocks() {
        let desc = NativeImageDesc::tex2d(98, 6, 6, 3);
        let sizes: Vec<_> = (0..3)
            .map(|l| {
                let p = read(&desc, 0, l, 0);
                (p.width, p.row_pitch, p.rows, p.size)
            })
            .collect();
        assert_eq!(sizes, [(6, 32, 2, 64), (3, 16, 1, 16), (1, 16, 1, 16)]);
    }

    #[test]
    fn a_change_from_a_level_is_read_in_title_levels() {
        let full = NativeImageDesc::tex2d(71, 256, 256, 9);
        let desc = super::super::shifted(&full, 4).expect("level 4 of 9");
        let p = read(&desc, 4, 4, 0);
        assert_eq!((p.mip, p.width, p.row_pitch, p.rows), (0, 16, 32, 4));
        assert_eq!(read(&desc, 4, 8, 0).mip, 4);
        for level in [0, 3, 9, 40] {
            match plain(&desc, &info(71), desc.usage, 4, level, 0) {
                Err(ReadError::NotHeld {
                    level: l,
                    first: 4,
                    levels: 5,
                }) => assert_eq!(l, level),
                other => panic!("title level {level}: {other:?}"),
            }
        }
    }

    #[test]
    fn an_array_is_read_a_slice_at_a_time_and_a_volume_whole() {
        let array = NativeImageDesc::tex2d_array(28, 64, 64, 6, 7);
        assert_eq!(read(&array, 0, 2, 5).slice, 5);
        assert_eq!(read(&array, 0, 2, 5).size, 16 * 16 * 4);
        assert!(matches!(
            plain(&array, &info(28), array.usage, 0, 2, 6),
            Err(ReadError::NoSlice {
                slice: 6,
                slices: 6
            })
        ));
        let volume = NativeImageDesc::tex3d(28, 64, 32, 16, 7);
        let p = read(&volume, 0, 1, 0);
        assert_eq!(
            (p.width, p.height, p.depth, p.slice_pitch, p.size),
            (32, 16, 8, 32 * 4 * 16, 32 * 4 * 16 * 8)
        );
        assert!(matches!(
            plain(&volume, &info(28), volume.usage, 0, 1, 1),
            Err(ReadError::NoSlice {
                slice: 1,
                slices: 1
            })
        ));
    }
}
