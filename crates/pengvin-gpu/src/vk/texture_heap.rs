//! Optimal-tiling images only: a block holds no linear resource, so `bufferImageGranularity` never separates neighbours.
//! [`TextureHeap::destroy`] runs only after every submission naming the image finished: its range is reused at once and keeps stale bytes.

pub mod ranges;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};
use pengvin_probe::{Mutex, MutexGuard};

pub use self::ranges::{BLOCK, Stats};
use self::ranges::{Fit, Place, Ranges, block_for_budget};
use super::VkError;
use super::context::VkContext;
use super::ffi::*;

const NOT_PLAIN: VkFlags = VK_IMAGE_CREATE_SPARSE_BINDING_BIT
    | VK_IMAGE_CREATE_SPARSE_RESIDENCY_BIT
    | VK_IMAGE_CREATE_SPARSE_ALIASED_BIT
    | VK_IMAGE_CREATE_DISJOINT_BIT;

pub struct TextureHeap {
    ctx: &'static VkContext,
    block: u64,
    state: Mutex<State>,
    calls: Arc<DriverCalls>,
}

#[derive(Debug, Default)]
pub struct DriverCalls {
    allocated: AtomicU64,
    freed: AtomicU64,
}

impl DriverCalls {
    pub fn allocated(&self) -> u64 {
        self.allocated.load(Ordering::Relaxed)
    }

    pub fn freed(&self) -> u64 {
        self.freed.load(Ordering::Relaxed)
    }
}

struct State {
    ranges: Ranges,
    memory: Vec<VkDeviceMemory>,
    images: u64,
}

#[must_use = "an image of the heap is given back with TextureHeap::destroy"]
pub struct HeapImage {
    pub image: VkImage,
    pub memory: VkDeviceMemory,
    pub offset: VkDeviceSize,
    pub requirements: VkMemoryRequirements,
    pub memory_type: u32,
    place: Option<Place>,
}

impl HeapImage {
    pub fn own_memory(&self) -> bool {
        self.place.is_none()
    }
}

impl TextureHeap {
    pub fn new(ctx: &'static VkContext) -> Self {
        let block = block_for_budget(ctx.card_budget_bytes());
        let state = State {
            ranges: Ranges::new(block),
            memory: Vec::new(),
            images: 0,
        };
        Self {
            ctx,
            block,
            state: Mutex::new(state),
            calls: Arc::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn create(&self, info: &VkImageCreateInfo) -> Result<HeapImage, VkError> {
        self.create_with(info, |size, memory_type, op| {
            self.allocate(size, memory_type, op)
        })
    }

    fn create_with(
        &self,
        info: &VkImageCreateInfo,
        allocate: impl Fn(u64, u32, &'static str) -> Result<VkDeviceMemory, VkError>,
    ) -> Result<HeapImage, VkError> {
        if info.flags & NOT_PLAIN != 0 {
            return Err(VkError::InvalidArgument(format!(
                "texture heap: image flags {:#x} ask for sparse or disjoint memory",
                info.flags
            )));
        }
        if info.tiling != VK_IMAGE_TILING_OPTIMAL {
            return Err(VkError::InvalidArgument(format!(
                "texture heap: tiling {} is not optimal, and a block holds no linear resource",
                info.tiling
            )));
        }
        let ctx = self.ctx;
        let mut image = VK_NULL_HANDLE;
        let made =
            unsafe { (ctx.dev.create_image)(ctx.device, info, std::ptr::null(), &mut image) };
        VkError::check("vkCreateImage(texture heap)", made)?;
        let mut requirements = VkMemoryRequirements::default();
        unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, image, &mut requirements) };
        let bound = self.bind(image, requirements, allocate);
        if bound.is_err() {
            unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
        }
        bound
    }

    fn bind(
        &self,
        image: VkImage,
        req: VkMemoryRequirements,
        allocate: impl Fn(u64, u32, &'static str) -> Result<VkDeviceMemory, VkError>,
    ) -> Result<HeapImage, VkError> {
        // An image of a format the device does not offer may be made with no memory asked (the
        // NVIDIA driver 620.73.04 so makes A2B10G10R10_SNORM_PACK32): a range of 0 bytes is not one
        // the ranges can take and give back.
        if req.size == 0 {
            return Err(VkError::Unsupported(
                "texture heap: the image asks for no memory (a format the device does not offer)"
                    .into(),
            ));
        }
        let ctx = self.ctx;
        let memory_type = ctx
            .find_memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, 0)
            .ok_or_else(|| {
                VkError::Unsupported(format!(
                    "texture heap: no DEVICE_LOCAL memory type in {:#x}",
                    req.memoryTypeBits
                ))
            })?;
        // The driver's allocation is made with the lock let go, so another image's bind or destroy
        // does not wait for it. Two binds that both find no room meanwhile make a block each: both
        // stay, and the next images fill them.
        let (fit, placed_in) = {
            let mut state = self.state();
            let fit = state.ranges.fit(memory_type, req.size, req.alignment);
            let placed_in = match fit {
                Fit::Placed(place) => state.memory[place.block],
                Fit::NewBlock(_) | Fit::Own => VK_NULL_HANDLE,
            };
            (fit, placed_in)
        };
        let (memory, place) = match fit {
            Fit::Placed(place) => (placed_in, Some(place)),
            Fit::NewBlock(key) => {
                let memory = allocate(self.block, memory_type, "vkAllocateMemory(texture block)")?;
                let mut state = self.state();
                let block = state.ranges.add_block(key);
                state.memory.push(memory);
                let place = state.ranges.take_in(block, req.size, req.alignment);
                tracing::debug!(
                    blocks = block + 1,
                    memory_type,
                    class = ?key.class,
                    "texture heap: a block of {} MiB made",
                    self.block >> 20
                );
                (
                    memory,
                    Some(place.expect("a new block holds an image no larger than a block")),
                )
            }
            Fit::Own => {
                let memory = allocate(req.size, memory_type, "vkAllocateMemory(texture, own)")?;
                self.state().ranges.own(req.size);
                (memory, None)
            }
        };
        let offset = place.map_or(0, |p| p.offset);
        let res = unsafe { (ctx.dev.bind_image_memory)(ctx.device, image, memory, offset) };
        let made = HeapImage {
            image,
            memory,
            offset,
            requirements: req,
            memory_type,
            place,
        };
        if res != VK_SUCCESS {
            self.give_back(&made);
            return Err(VkError::Vulkan("vkBindImageMemory(texture heap)", res));
        }
        self.state().images += 1;
        Ok(made)
    }

    #[track_caller]
    fn allocate(
        &self,
        size: u64,
        memory_type: u32,
        op: &'static str,
    ) -> Result<VkDeviceMemory, VkError> {
        let info = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            allocationSize: size,
            memoryTypeIndex: memory_type,
        };
        let mut memory = VK_NULL_HANDLE;
        let ctx = self.ctx;
        let res =
            unsafe { (ctx.dev.allocate_memory)(ctx.device, &info, std::ptr::null(), &mut memory) };
        VkError::check(op, res)?;
        self.calls.allocated.fetch_add(1, Ordering::Relaxed);
        Ok(memory)
    }

    fn free(&self, memory: VkDeviceMemory) {
        self.calls.freed.fetch_add(1, Ordering::Relaxed);
        unsafe { (self.ctx.dev.free_memory)(self.ctx.device, memory, std::ptr::null()) };
    }

    fn give_back(&self, image: &HeapImage) {
        let mut state = self.state();
        match image.place {
            Some(place) => state.ranges.give(place),
            None => {
                self.free(image.memory);
                state.ranges.own_gone(image.requirements.size);
            }
        }
    }

    pub fn destroy(&self, image: HeapImage) {
        unsafe { (self.ctx.dev.destroy_image)(self.ctx.device, image.image, std::ptr::null()) };
        self.give_back(&image);
        self.state().images -= 1;
    }

    pub fn stats(&self) -> Stats {
        self.state().ranges.stats()
    }

    pub fn images(&self) -> u64 {
        self.state().images
    }

    pub fn driver_calls(&self) -> Arc<DriverCalls> {
        Arc::clone(&self.calls)
    }
}

impl Drop for TextureHeap {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if state.images > 0 {
            tracing::warn!(
                images = state.images,
                "texture heap: dropped with images still bound in it"
            );
        }
        for memory in std::mem::take(&mut state.memory) {
            self.calls.freed.fetch_add(1, Ordering::Relaxed);
            unsafe { (self.ctx.dev.free_memory)(self.ctx.device, memory, std::ptr::null()) };
        }
    }
}

#[cfg(test)]
mod tests;
