use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::d3d12x::backend::{self, VkAccessFlags2, VkPipelineStageFlags2, VkSemaphore};
use crate::vk::ffi::*;
use crate::vk::compose::Output;
use crate::vk::{Composer, Plane, VkBufferAlloc, VkContext, VkError};

const PATIENCE: Duration = Duration::from_secs(20);

/// Takes the width, the height and the pixels read back.
pub(crate) type Done = Box<dyn FnOnce(u32, u32, &[u8]) + Send>;

pub(crate) fn read_region(plane: Plane<'_>, rect: [i32; 4], waits: &[(VkSemaphore, u64)], done: Done) -> bool {
    let Some(vk) = backend::get() else {
        return false;
    };
    if rect[2] <= 0 || rect[3] <= 0 {
        return false;
    }
    let extent = VkExtent2D { width: rect[2] as u32, height: rect[3] as u32 };
    let plane = Plane { source: Some([rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]]), placement: None, key: None, ..plane };
    match Readback::record(vk.ctx, &[plane], extent, waits) {
        Ok(job) => {
            job.finish(done);
            true
        }
        Err(why) => {
            tracing::warn!(%why, "splash: the prompts' extent was not read");
            false
        }
    }
}

/// The planes composed as presented, `extent` in size, read back as RGBA8 to `done` on a thread of its own.
pub(crate) fn read_planes(planes: &[Plane<'_>], extent: VkExtent2D, waits: &[(VkSemaphore, u64)], done: Done) -> Result<(), VkError> {
    let vk = backend::get().ok_or_else(|| VkError::Unsupported("no backend".into()))?;
    if planes.is_empty() || extent.width == 0 || extent.height == 0 {
        return Err(VkError::InvalidArgument("nothing to read".into()));
    }
    Readback::record(vk.ctx, planes, extent, waits)?.finish(done);
    Ok(())
}

fn composer(ctx: &'static VkContext) -> Option<&'static Composer> {
    static COMPOSER: OnceLock<Option<Composer>> = OnceLock::new();
    COMPOSER
        .get_or_init(|| match Composer::new(ctx, VK_FORMAT_R8G8B8A8_UNORM, Output::Sdr) {
            Ok(c) => Some(c),
            Err(why) => {
                tracing::warn!(%why, "capture: no composer, nothing is captured");
                None
            }
        })
        .as_ref()
}

struct ImageArea {
    image: VkImage,
    layout: VkImageLayout,
    aspect: VkFlags,
    origin: VkOffset3D,
    extent: VkExtent2D,
}

impl ImageArea {
    fn whole(image: VkImage, layout: VkImageLayout, aspect: VkFlags, extent: VkExtent2D) -> Self {
        Self { image, layout, aspect, origin: VkOffset3D { x: 0, y: 0, z: 0 }, extent }
    }
}

fn copy_image(ctx: &VkContext, cmd: VkCommandBuffer, area: ImageArea, buffer: VkBuffer, offset: u64) {
    let ImageArea { image, layout, aspect, origin, extent } = area;
    let region = VkBufferImageCopy2 {
        sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
        pNext: std::ptr::null(),
        bufferOffset: offset,
        bufferRowLength: 0,
        bufferImageHeight: 0,
        imageSubresource: VkImageSubresourceLayers { aspectMask: aspect, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
        imageOffset: origin,
        imageExtent: VkExtent3D { width: extent.width, height: extent.height, depth: 1 },
    };
    let copy = VkCopyImageToBufferInfo2 {
        sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
        pNext: std::ptr::null(),
        srcImage: image,
        srcImageLayout: layout,
        dstBuffer: buffer,
        regionCount: 1,
        pRegions: &region,
    };
    unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
}

fn copy_barrier(ctx: &VkContext, cmd: VkCommandBuffer, src: (VkPipelineStageFlags2, VkAccessFlags2),
                dst: (VkPipelineStageFlags2, VkAccessFlags2)) {
    let mem = VkMemoryBarrier2 {
        sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        pNext: std::ptr::null(),
        srcStageMask: src.0,
        srcAccessMask: src.1,
        dstStageMask: dst.0,
        dstAccessMask: dst.1,
    };
    let dep = VkDependencyInfo {
        sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        pNext: std::ptr::null(),
        dependencyFlags: 0,
        memoryBarrierCount: 1,
        pMemoryBarriers: &mem,
        bufferMemoryBarrierCount: 0,
        pBufferMemoryBarriers: std::ptr::null(),
        imageMemoryBarrierCount: 0,
        pImageMemoryBarriers: std::ptr::null(),
    };
    unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
}

struct Canvas {
    ctx: &'static VkContext,
    image: VkImage,
    memory: VkDeviceMemory,
    view: VkImageView,
}

impl Canvas {
    fn new(ctx: &'static VkContext, extent: VkExtent2D, format: VkFormat) -> Result<Canvas, VkError> {
        let mut canvas = Canvas { ctx, image: VK_NULL_HANDLE, memory: VK_NULL_HANDLE, view: VK_NULL_HANDLE };
        let info = VkImageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            imageType: VK_IMAGE_TYPE_2D,
            format,
            extent: VkExtent3D { width: extent.width.max(1), height: extent.height.max(1), depth: 1 },
            mipLevels: 1,
            arrayLayers: 1,
            samples: VK_SAMPLE_COUNT_1_BIT,
            tiling: VK_IMAGE_TILING_OPTIMAL,
            usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
            sharingMode: VK_SHARING_MODE_EXCLUSIVE,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
            initialLayout: VK_IMAGE_LAYOUT_UNDEFINED,
        };
        VkError::check("vkCreateImage(capture)", unsafe { (ctx.dev.create_image)(ctx.device, &info, std::ptr::null(), &mut canvas.image) })?;
        let mut reqs = VkMemoryRequirements::default();
        unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, canvas.image, &mut reqs) };
        let kind = ctx
            .find_memory_type(reqs.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, 0)
            .ok_or_else(|| VkError::Unsupported("no card memory for the capture".into()))?;
        let alloc = VkMemoryAllocateInfo { sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, pNext: std::ptr::null(), allocationSize: reqs.size, memoryTypeIndex: kind };
        crate::footprint::site(crate::footprint::Site::Capture);
        VkError::check("vkAllocateMemory(capture)", unsafe { (ctx.dev.allocate_memory)(ctx.device, &alloc, std::ptr::null(), &mut canvas.memory) })?;
        VkError::check("vkBindImageMemory(capture)", unsafe { (ctx.dev.bind_image_memory)(ctx.device, canvas.image, canvas.memory, 0) })?;
        let view = VkImageViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            image: canvas.image,
            viewType: VK_IMAGE_VIEW_TYPE_2D,
            format,
            components: VkComponentMapping::default(),
            subresourceRange: VkImageSubresourceRange { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, baseMipLevel: 0, levelCount: 1, baseArrayLayer: 0, layerCount: 1 },
        };
        VkError::check("vkCreateImageView(capture)", unsafe { (ctx.dev.create_image_view)(ctx.device, &view, std::ptr::null(), &mut canvas.view) })?;
        Ok(canvas)
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        let (dev, device) = (&self.ctx.dev, self.ctx.device);
        unsafe {
            if self.view != VK_NULL_HANDLE {
                (dev.destroy_image_view)(device, self.view, std::ptr::null());
            }
            if self.image != VK_NULL_HANDLE {
                (dev.destroy_image)(device, self.image, std::ptr::null());
            }
            if self.memory != VK_NULL_HANDLE {
                (dev.free_memory)(device, self.memory, std::ptr::null());
            }
        }
    }
}

struct Readback {
    ctx: &'static VkContext,
    canvas: Canvas,
    buffer: Option<VkBufferAlloc>,
    pool: VkCommandPool,
    fence: VkFence,
    extent: VkExtent2D,
}

impl Readback {
    fn record(ctx: &'static VkContext, planes: &[Plane<'_>], extent: VkExtent2D, waits: &[(VkSemaphore, u64)]) -> Result<Readback, VkError> {
        let composer = composer(ctx).ok_or_else(|| VkError::InvalidArgument("no composer".into()))?;
        let canvas = Canvas::new(ctx, extent, VK_FORMAT_R8G8B8A8_UNORM)?;
        let mut job = Readback { ctx, canvas, buffer: None, pool: VK_NULL_HANDLE, fence: VK_NULL_HANDLE, extent };
        job.buffer = Some(ctx.create_buffer(
            u64::from(extent.width) * u64::from(extent.height) * 4,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT,
            false,
        )?);
        let queue = ctx.graphics_queue();
        let pool_info = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_TRANSIENT_BIT,
            queueFamilyIndex: queue.family(),
        };
        VkError::check("vkCreateCommandPool(capture)", unsafe { (ctx.dev.create_command_pool)(ctx.device, &pool_info, std::ptr::null(), &mut job.pool) })?;
        let fence_info = VkFenceCreateInfo { sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, pNext: std::ptr::null(), flags: 0 };
        VkError::check("vkCreateFence(capture)", unsafe { (ctx.dev.create_fence)(ctx.device, &fence_info, std::ptr::null(), &mut job.fence) })?;
        let alloc_info = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: job.pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: 1,
        };
        let mut cmd: VkCommandBuffer = 0;
        VkError::check("vkAllocateCommandBuffers(capture)", unsafe { (ctx.dev.allocate_command_buffers)(ctx.device, &alloc_info, &mut cmd) })?;
        let begin = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            pInheritanceInfo: std::ptr::null(),
        };
        VkError::check("vkBeginCommandBuffer(capture)", unsafe { (ctx.dev.begin_command_buffer)(cmd, &begin) })?;
        let buffer = job.buffer.as_ref().map_or(VK_NULL_HANDLE, |b| b.buffer);
        composer.record_alone(cmd, planes, (job.canvas.image, job.canvas.view), extent, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        copy_image(ctx, cmd, ImageArea::whole(job.canvas.image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_ASPECT_COLOR_BIT, extent), buffer, 0);
        copy_barrier(ctx, cmd, (VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT),
            (VK_PIPELINE_STAGE_2_HOST_BIT, VK_ACCESS_2_HOST_READ_BIT));
        VkError::check("vkEndCommandBuffer(capture)", unsafe { (ctx.dev.end_command_buffer)(cmd) })?;
        let wait_infos: Vec<VkSemaphoreSubmitInfo> = waits
            .iter()
            .map(|&(semaphore, value)| VkSemaphoreSubmitInfo {
                sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
                pNext: std::ptr::null(),
                semaphore,
                value,
                stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                deviceIndex: 0,
            })
            .collect();
        let cmd_info = VkCommandBufferSubmitInfo { sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO, pNext: std::ptr::null(), commandBuffer: cmd, deviceMask: 0 };
        let submit = VkSubmitInfo2 {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            pNext: std::ptr::null(),
            flags: 0,
            waitSemaphoreInfoCount: wait_infos.len() as u32,
            pWaitSemaphoreInfos: wait_infos.as_ptr(),
            commandBufferInfoCount: 1,
            pCommandBufferInfos: &cmd_info,
            signalSemaphoreInfoCount: 0,
            pSignalSemaphoreInfos: std::ptr::null(),
        };
        queue.submit2(ctx, &[submit], job.fence)?;
        Ok(job)
    }

    fn finish(self, done: Done) {
        let job = std::mem::ManuallyDrop::new(self);
        let spawned = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "pengvin capture", 0, move || {
            let job = std::mem::ManuallyDrop::into_inner(job);
            let waited = Instant::now();
            let wait = |ns| unsafe { (job.ctx.dev.wait_for_fences)(job.ctx.device, 1, &job.fence, VK_TRUE, ns) };
            let mut result = wait(100_000_000);
            while result == VK_TIMEOUT && waited.elapsed() < PATIENCE && crate::d3d12x::lost().is_none() {
                result = wait(100_000_000);
            }
            if result != VK_SUCCESS {
                while result == VK_TIMEOUT && crate::d3d12x::lost().is_none() {
                    result = wait(1_000_000_000);
                }
                if result != VK_SUCCESS {
                    tracing::warn!(result, "capture: fence completion unknown; its resources are retained");
                    let _retained = std::mem::ManuallyDrop::new(job);
                }
                return;
            }
            let mapped = job.buffer.as_ref().map_or(std::ptr::null_mut(), |b| b.mapped);
            let (w, h) = (job.extent.width, job.extent.height);
            // SAFETY: the fence passed, so the copy into the mapped buffer of w * h * 4 bytes is done.
            done(w, h, unsafe { std::slice::from_raw_parts(mapped, w as usize * h as usize * 4) });
        });
        if let Err(e) = spawned {
            tracing::warn!(%e, "capture: no thread to finish it");
        }
    }
}

impl Drop for Readback {
    fn drop(&mut self) {
        let ctx = self.ctx;
        if self.fence != VK_NULL_HANDLE {
            unsafe { (ctx.dev.destroy_fence)(ctx.device, self.fence, std::ptr::null()) };
        }
        if self.pool != VK_NULL_HANDLE {
            unsafe { (ctx.dev.destroy_command_pool)(ctx.device, self.pool, std::ptr::null()) };
        }
        if let Some(buffer) = self.buffer.take() {
            ctx.destroy_buffer_alloc(buffer);
        }
    }
}

unsafe impl Send for Readback {}

