//! Optimal-tiling images only: a block holds no linear resource, so `bufferImageGranularity` never separates neighbours.
//! [`TextureHeap::destroy`] runs only after every submission naming the image finished: its range is reused at once and keeps stale bytes.

pub mod ranges;

use pengvin_probe::{Mutex, MutexGuard};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

pub use self::ranges::{BLOCK, Stats};
use self::ranges::{Fit, Key, Place, Ranges, block_for_budget};
use super::VkError;
use super::context::VkContext;
use super::ffi::*;

const NOT_PLAIN: VkFlags = VK_IMAGE_CREATE_SPARSE_BINDING_BIT
    | VK_IMAGE_CREATE_SPARSE_RESIDENCY_BIT
    | VK_IMAGE_CREATE_SPARSE_ALIASED_BIT
    | VK_IMAGE_CREATE_DISJOINT_BIT;

const MEMORY_TYPES: usize = 32;
const KEYS: usize = MEMORY_TYPES * 2;
const KEEP_EMPTY: Duration = Duration::from_secs(2);

impl Key {
    fn index(self) -> usize {
        self.memory_type as usize * 2 + self.class as usize
    }
}

pub struct TextureHeap {
    ctx: &'static VkContext,
    block: u64,
    state: Mutex<State>,
    expansion: [Mutex<()>; KEYS],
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

struct Slot {
    memory: VkDeviceMemory,
    empty_since: Instant,
}

struct State {
    ranges: Ranges,
    memory: Vec<VkDeviceMemory>,
    slots: Vec<Slot>,
    images: u64,
}

impl State {
    fn add_block(&mut self, key: Key, memory: VkDeviceMemory) -> usize {
        let block = self.ranges.add_block(key);
        let slot = Slot {
            memory,
            empty_since: Instant::now(),
        };
        if block == self.slots.len() {
            self.slots.push(slot);
        } else {
            debug_assert_eq!(self.slots[block].memory, VK_NULL_HANDLE);
            self.slots[block] = slot;
        }
        block
    }

    fn reclaimable(&self, urgent: bool) -> impl Iterator<Item = (usize, Key)> {
        let now = Instant::now();
        let mut spare = [false; MEMORY_TYPES];
        self.ranges.empty().filter(move |&(block, key)| {
            urgent || (std::mem::replace(&mut spare[key.memory_type as usize], true)
                && now.duration_since(self.slots[block].empty_since) >= KEEP_EMPTY)
        })
    }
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
            memory: Vec::new(),
            ranges: Ranges::new(block),
            memory: Vec::new(),
            images: 0,
        };
        Self {
            ctx,
            block,
            state: Mutex::new(state),
            expansion: [const { Mutex::new(()) }; KEYS],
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
        let mut expanding = None;
        let (memory, place) = loop {
            let mut state = self.state();
            match state.ranges.pack(memory_type, req.size, req.alignment) {
                Fit::Placed(place) => break (state.slots[place.block].memory, Some(place)),
                Fit::NewBlock(key) if expanding.is_none() => {
                    drop(state);
                    expanding = Some(
                        self.expansion[key.index()]
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner),
                    );
                }
                Fit::NewBlock(key) => {
                    drop(state);
                    let memory = match allocate(BLOCK, memory_type, "vkAllocateMemory(texture block)") {
                        Err(err @ VkError::Vulkan(_, VK_ERROR_OUT_OF_DEVICE_MEMORY)) => {
                            state = self.state();
                            let place = state.ranges.pack_any_class(memory_type, req.size, req.alignment).ok_or(err)?;
                            break (state.slots[place.block].memory, Some(place));
                        }
                        other => other?,
                    };
                    state = self.state();
                    let block = state.add_block(key, memory);
                    tracing::debug!(
                        block,
                        memory_type,
                        class = ?key.class,
                        "texture heap: a block of {} MiB made",
                        BLOCK >> 20
                    );
                    let place = state
                        .ranges
                        .take_in(block, req.size, req.alignment)
                        .expect("an empty block holds an image no larger than a block");
                    break (state.slots[block].memory, Some(place));
                }
                Fit::Own => {
                    drop(state);
                    let memory = allocate(req.size, memory_type, "vkAllocateMemory(texture, own)")?;
                    self.state().ranges.own(req.size);
                    break (memory, None);
                }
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
        crate::footprint::site(crate::footprint::Site::TextureHeap);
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
        if let Some(place) = image.place {
            let mut state = self.state();
            state.ranges.give(place);
            if state.ranges.is_empty(place.block) {
                state.slots[place.block].empty_since = Instant::now();
            }
        } else {
            self.state().ranges.own_gone(image.requirements.size);
            self.free(image.memory);
        }
    }

    pub(crate) fn trim_one(&self, heap: u32, urgent: bool) -> bool {
        let memory = {
            let Ok(mut state) = self.state.try_lock() else {
                return false;
            };
            let types = &self.ctx.memory_properties.memoryTypes;
            let candidate = state
                .reclaimable(urgent)
                .find(|(_, key)| types[key.memory_type as usize].heapIndex == heap);
            let Some((block, _)) = candidate else {
                return false;
            };
            state.ranges.retire(block);
            std::mem::take(&mut state.slots[block].memory)
        };
        self.free(memory);
        pengvin_probe::tally!("streamed: empty texture heap bytes returned", BLOCK);
        true
    }

    pub fn destroy(&self, image: HeapImage) {
        unsafe { (self.ctx.dev.destroy_image)(self.ctx.device, image.image, std::ptr::null()) };
        self.give_back(&image);
        self.state().images -= 1;
    }

    pub fn stats(&self) -> Stats {
        let state = self.state();
        let mut stats = state.ranges.stats();
        if stats.empty_bytes > BLOCK {
            stats.reclaimable_bytes = state.reclaimable(false).count() as u64 * BLOCK;
        }
        stats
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
        for slot in std::mem::take(&mut state.slots) {
            if slot.memory != VK_NULL_HANDLE {
                self.free(slot.memory);
            }
        }
    }
}

#[cfg(test)]
mod tests;
