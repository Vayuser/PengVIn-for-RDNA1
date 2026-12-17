//! The performance HUD (F3, `display.perf_hud`): drawn on the CPU and copied onto the swapchain image
//! after the picture is composed, so it needs no pipeline of its own. With frame generation it is copied onto
//! each frame AMD shows, after generation (`Hud::record_held`), so it is never generated.

mod encode;
mod font;
mod layout;
mod model;
mod paint;
mod stats;

use std::time::Instant;

use pengvin_core::hud::Level;

use crate::vk::context::{VkBufferAlloc, VkContext};
use crate::vk::ffi::*;

/// How often the numbers change: a digit that changes every frame cannot be read.
const REFRESH_NS: u64 = 250_000_000;

struct Panel {
    level: Level,
    output: (u32, u32),
    layout: layout::Layout,
    times: model::Times,
    built_ns: u64,
}

pub(crate) struct Hud {
    started: Instant,
    frames: model::Frames,
    frame: u64,
    panel: Option<Panel>,
    /// One staging buffer a frame in flight: the present's fence says its copy is done.
    staging: Vec<Option<VkBufferAlloc>>,
    /// The panel on the card for the frames AMD shows of one present. Its commands run on the queue after the
    /// present's, so the next present's copy into it waits for them with a barrier.
    held: Option<VkBufferAlloc>,
}

/// The panel `Hud::record_held` left on the card, for `copy` onto each frame shown.
pub(crate) struct Held {
    pub buffer: VkBuffer,
    pub margin: u32,
    pub size: VkExtent2D,
}

/// What the present knows of the picture.
pub(crate) struct Picture {
    pub image: VkImage,
    pub extent: VkExtent2D,
    /// The size of the picture the title presents, before it is fitted to the window.
    pub title: (u32, u32),
    pub format: VkFormat,
    /// The image is HDR10 (ST 2084).
    pub pq: bool,
    /// With frame generation, the running count of frames it has shown.
    pub shown: Option<u64>,
}

impl Hud {
    pub(crate) fn new(frames_in_flight: usize) -> Hud {
        Hud {
            started: Instant::now(),
            frames: model::Frames::default(),
            frame: 0,
            panel: None,
            staging: (0..frames_in_flight).map(|_| None).collect(),
            held: None,
        }
    }

    /// One presented frame: records the HUD's copy into `cmd`, which the caller has left with the
    /// image ready to present. The slot's fence must have been waited for.
    pub(crate) fn record(&mut self, ctx: &VkContext, cmd: VkCommandBuffer, slot: usize, picture: &Picture) {
        if let Some((buffer, margin, size)) = self.paint(ctx, slot, picture) {
            copy(ctx, cmd, buffer, picture.image, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, margin, size);
        }
    }

    /// One presented frame whose shown frames AMD draws later on the same queue: records the panel's copy into
    /// `held` into `cmd`, for `copy` onto each of them. The slot's fence must have been waited for.
    pub(crate) fn record_held(&mut self, ctx: &VkContext, cmd: VkCommandBuffer, slot: usize, picture: &Picture) -> Option<Held> {
        let (staging, margin, size) = self.paint(ctx, slot, picture)?;
        let bytes = u64::from(size.width) * u64::from(size.height) * 4;
        if self.held.as_ref().is_none_or(|b| b.size < bytes) {
            if let Some(small) = self.held.take() {
                // AMD's frames of earlier presents may still read it; a bigger panel is rare (a new level or size).
                let _ = ctx.graphics_queue().wait_idle(ctx);
                ctx.destroy_buffer_alloc(small);
            }
            let made = ctx.create_buffer(
                bytes,
                VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                false,
            );
            match made {
                Ok(buffer) => self.held = Some(buffer),
                Err(e) => {
                    tracing::warn!("performance HUD: no buffer for the frames shown: {e}");
                    return None;
                }
            }
        }
        let held = self.held.as_ref()?.buffer;
        let barrier = |src_stage, src_access, dst_stage, dst_access| {
            let memory = VkMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                pNext: std::ptr::null(),
                srcStageMask: src_stage,
                srcAccessMask: src_access,
                dstStageMask: dst_stage,
                dstAccessMask: dst_access,
            };
            let info = VkDependencyInfo {
                sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                pNext: std::ptr::null(),
                dependencyFlags: 0,
                memoryBarrierCount: 1,
                pMemoryBarriers: &memory,
                bufferMemoryBarrierCount: 0,
                pBufferMemoryBarriers: std::ptr::null(),
                imageMemoryBarrierCount: 0,
                pImageMemoryBarriers: std::ptr::null(),
            };
            // SAFETY: a barrier in a command buffer being recorded.
            unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &info) };
        };
        // The frames AMD showed of the last present read it after that present's commands, on this queue.
        barrier(VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_NONE, VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT);
        let region = VkBufferCopy { srcOffset: 0, dstOffset: 0, size: bytes };
        // SAFETY: both buffers hold `bytes`; outside a render pass.
        unsafe { (ctx.dev.cmd_copy_buffer)(cmd, staging, held, 1, &region) };
        barrier(VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_MEMORY_READ_BIT);
        Some(Held { buffer: held, margin, size })
    }

    /// Counts the frame and paints the panel into the slot's staging buffer: the buffer, the margin and the size.
    fn paint(&mut self, ctx: &VkContext, slot: usize, picture: &Picture) -> Option<(VkBuffer, u32, VkExtent2D)> {
        let now = self.started.elapsed().as_nanos() as u64;
        self.frames.frame(now, picture.shown);
        self.frame += 1;
        let level = pengvin_core::hud::level();
        if level == Level::Off {
            self.panel = None;
            return None;
        }
        let encode = encode::encoder(picture.format, picture.pq)?;
        let output = (picture.extent.width, picture.extent.height);
        if self.panel.as_ref().is_none_or(|p| p.level != level || p.output != output || now - p.built_ns >= REFRESH_NS) {
            let times = self.frames.times();
            let stats = stats::gather(ctx, output, picture.title, picture.pq);
            let layout = layout::lay_out(level, font::atlas_for_rows(output.1), &times, &stats);
            self.panel = Some(Panel { level, output, layout, times, built_ns: now });
        }
        let panel = self.panel.as_ref()?;

        let still = &panel.layout.canvas;
        let margin = (24.0 * panel.layout.scale).round() as u32;
        let (width, height) = (still.width as u32, still.height as u32);
        if margin + width > output.0 || margin + height > output.1 {
            return None; // the picture cannot hold this level
        }
        let mut canvas = paint::Canvas {
            width: still.width,
            height: still.height,
            pixels: still.pixels.clone(),
            atlas: still.atlas,
        };
        if let Some(graph) = &panel.layout.graph {
            graph.draw(&mut canvas, &self.frames.columns(graph.columns()), &panel.times, panel.layout.scale);
        }
        if let Some(at) = panel.layout.frame_at {
            layout::frame_number(&mut canvas, at, panel.layout.tracking_64, self.frame);
        }

        let bytes = u64::from(width) * u64::from(height) * 4;
        let buffer = self.buffer(ctx, slot, bytes)?;
        // SAFETY: the buffer is mapped, host coherent and at least `bytes` long, and the card is
        // done with it: its slot's fence was waited for.
        let texels = unsafe { std::slice::from_raw_parts_mut(buffer.mapped.cast::<u32>(), canvas.pixels.len()) };
        // Most neighbours share a colour, and an HDR10 encode is not free.
        let mut last = ([0u8; 3], encode([0; 3]));
        for (texel, &pixel) in texels.iter_mut().zip(&canvas.pixels) {
            if pixel != last.0 {
                last = (pixel, encode(pixel));
            }
            *texel = last.1;
        }
        Some((buffer.buffer, margin, VkExtent2D { width, height }))
    }

    fn buffer(&mut self, ctx: &VkContext, slot: usize, bytes: u64) -> Option<&VkBufferAlloc> {
        let held = self.staging.get_mut(slot)?;
        if held.as_ref().is_none_or(|b| b.size < bytes) {
            if let Some(small) = held.take() {
                ctx.destroy_buffer_alloc(small);
            }
            let made = ctx.create_buffer(
                bytes,
                VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                false,
            );
            match made {
                Ok(buffer) => *held = Some(buffer),
                Err(e) => {
                    tracing::warn!("performance HUD: no staging buffer: {e}");
                    return None;
                }
            }
        }
        held.as_ref().filter(|b| !b.mapped.is_null())
    }

    /// The card must be idle.
    pub(crate) fn destroy(&mut self, ctx: &VkContext) {
        for held in &mut self.staging {
            if let Some(buffer) = held.take() {
                ctx.destroy_buffer_alloc(buffer);
            }
        }
        if let Some(buffer) = self.held.take() {
            ctx.destroy_buffer_alloc(buffer);
        }
    }
}

/// Copies the panel in `buffer` onto `image` at `margin`, leaving the image in `layout`.
pub(crate) fn copy(ctx: &VkContext, cmd: VkCommandBuffer, buffer: VkBuffer, image: VkImage, layout: VkImageLayout, margin: u32, size: VkExtent2D) {
    let transition = |old, new, src_access, dst_access| {
        crate::vk::retile::cmd_transition_image(
            ctx,
            cmd,
            image,
            VK_IMAGE_ASPECT_COLOR_BIT,
            old,
            new,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            src_access,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            dst_access,
        );
    };
    transition(
        layout,
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        VK_ACCESS_2_MEMORY_WRITE_BIT,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
    );
    let region = VkBufferImageCopy2 {
        sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
        pNext: std::ptr::null(),
        bufferOffset: 0,
        bufferRowLength: 0,
        bufferImageHeight: 0,
        imageSubresource: VkImageSubresourceLayers {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            mipLevel: 0,
            baseArrayLayer: 0,
            layerCount: 1,
        },
        imageOffset: VkOffset3D { x: margin as i32, y: margin as i32, z: 0 },
        imageExtent: VkExtent3D { width: size.width, height: size.height, depth: 1 },
    };
    let info = VkCopyBufferToImageInfo2 {
        sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
        pNext: std::ptr::null(),
        srcBuffer: buffer,
        dstImage: image,
        dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        regionCount: 1,
        pRegions: &region,
    };
    // SAFETY: outside a render pass, the buffer holds the region and the region is inside the image.
    unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &info) };
    transition(
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        layout,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_ACCESS_2_MEMORY_READ_BIT,
    );
}
