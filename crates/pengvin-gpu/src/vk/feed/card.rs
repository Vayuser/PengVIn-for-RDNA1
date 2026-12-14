
use std::collections::VecDeque;

use super::super::context::VkQueueHandle;
use super::super::ffi::*;
use super::super::host::ArenaMissing;
use super::{Copies, Region, SendResult};

pub const STAGING: u64 = 64 << 20;

pub const BUDGET: usize = (STAGING / 4) as usize;

#[derive(Debug)]
pub(super) struct Ring {
    size: u64,
    head: u64,
    used: VecDeque<(u64, u64, u64)>,
}

impl Ring {
    pub fn new(size: u64) -> Self {
        Self {
            size,
            head: 0,
            used: VecDeque::new(),
        }
    }

    pub fn room(&self, len: u64) -> Option<u64> {
        if len > self.size {
            return None;
        }
        let Some(&(_, oldest, _)) = self.used.front() else {
            return Some(0);
        };
        if oldest < self.head {
            if self.head + len <= self.size {
                Some(self.head)
            } else {
                (len <= oldest).then_some(0)
            }
        } else {
            (self.head + len <= oldest).then_some(self.head)
        }
    }

    pub fn taken(&mut self, value: u64, at: u64, len: u64) {
        self.head = at + len;
        self.used.push_back((value, at, at + len));
    }

    pub fn settle(&mut self, reached: u64) {
        while self
            .used
            .front()
            .is_some_and(|&(value, _, _)| value <= reached)
        {
            self.used.pop_front();
        }
        if self.used.is_empty() {
            self.head = 0;
        }
    }

    pub fn oldest(&self) -> Option<u64> {
        self.used.front().map(|&(value, _, _)| value)
    }
}

pub struct On<'a> {
    pub device: VkDevice,
    pub dev: &'a VkDeviceFns,
    pub queue: VkQueueHandle,
    pub memory: &'a VkPhysicalDeviceMemoryProperties,
    pub arena: VkBuffer,
    pub origin: u64,
}

pub struct VkCopies {
    device: VkDevice,
    queue: VkQueueHandle,
    arena: VkBuffer,
    origin: u64,
    clock: VkSemaphore,
    staging: VkBuffer,
    memory: VkDeviceMemory,
    mapped: *mut u8,
    ring: Ring,
    pool: VkCommandPool,
    running: VecDeque<(u64, VkCommandBuffer)>,
    spare: Vec<VkCommandBuffer>,
    destroy_buffer: PFN_vkDestroyBuffer,
    free_memory: PFN_vkFreeMemory,
    destroy_semaphore: PFN_vkDestroySemaphore,
    destroy_command_pool: PFN_vkDestroyCommandPool,
    allocate_command_buffers: PFN_vkAllocateCommandBuffers,
    reset_command_buffer: PFN_vkResetCommandBuffer,
    begin_command_buffer: PFN_vkBeginCommandBuffer,
    end_command_buffer: PFN_vkEndCommandBuffer,
    cmd_copy_buffer: PFN_vkCmdCopyBuffer,
    queue_submit2: PFN_vkQueueSubmit2,
    get_semaphore_counter_value: PFN_vkGetSemaphoreCounterValue,
}

// SAFETY: the mapped staging memory is written only under the feed's lock.
unsafe impl Send for VkCopies {}

fn buffer_copies(origin: u64, at: u64, regions: &[Region]) -> Result<Vec<VkBufferCopy>, VkResult> {
    regions
        .iter()
        .map(|region| {
            Ok(VkBufferCopy {
                srcOffset: at + region.from,
                dstOffset: region
                    .at
                    .checked_sub(origin)
                    .ok_or(VK_ERROR_INITIALIZATION_FAILED)?,
                size: region.len,
            })
        })
        .collect()
}

fn staging_type(memory: &VkPhysicalDeviceMemoryProperties, allowed: u32) -> Option<u32> {
    let want = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let types = &memory.memoryTypes[..(memory.memoryTypeCount as usize).min(32)];
    (0..types.len() as u32)
        .filter(|&kind| {
            allowed & (1 << kind) != 0 && types[kind as usize].propertyFlags & want == want
        })
        .min_by_key(|&kind| {
            types[kind as usize].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT != 0
        })
}

impl VkCopies {
    pub fn new(on: On<'_>) -> Result<(Self, VkSemaphore), ArenaMissing> {
        let On {
            device,
            dev,
            queue,
            memory,
            arena,
            origin,
        } = on;
        let unmade = |call, result| ArenaMissing::Made { call, result };
        let kind = VkSemaphoreTypeCreateInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO,
            pNext: std::ptr::null(),
            semaphoreType: VK_SEMAPHORE_TYPE_TIMELINE,
            initialValue: 0,
        };
        let info = VkSemaphoreCreateInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
            pNext: (&raw const kind).cast(),
            flags: 0,
        };
        let mut clock = VK_NULL_HANDLE;
        let made = unsafe { (dev.create_semaphore)(device, &info, std::ptr::null(), &mut clock) };
        if made != VK_SUCCESS {
            return Err(unmade("vkCreateSemaphore", made));
        }
        let mut copies = Self {
            device,
            queue,
            arena,
            origin,
            clock,
            staging: VK_NULL_HANDLE,
            memory: VK_NULL_HANDLE,
            mapped: std::ptr::null_mut(),
            ring: Ring::new(STAGING),
            pool: VK_NULL_HANDLE,
            running: VecDeque::new(),
            spare: Vec::new(),
            destroy_buffer: dev.destroy_buffer,
            free_memory: dev.free_memory,
            destroy_semaphore: dev.destroy_semaphore,
            destroy_command_pool: dev.destroy_command_pool,
            allocate_command_buffers: dev.allocate_command_buffers,
            reset_command_buffer: dev.reset_command_buffer,
            begin_command_buffer: dev.begin_command_buffer,
            end_command_buffer: dev.end_command_buffer,
            cmd_copy_buffer: dev.cmd_copy_buffer,
            queue_submit2: dev.queue_submit2,
            get_semaphore_counter_value: dev.get_semaphore_counter_value,
        };
        let give_up = |mut copies: Self, call, result| {
            unsafe { copies.destroy() };
            Err(unmade(call, result))
        };
        let info = VkBufferCreateInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            size: STAGING,
            usage: VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
            sharingMode: VK_SHARING_MODE_EXCLUSIVE,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
        };
        let made =
            unsafe { (dev.create_buffer)(device, &info, std::ptr::null(), &mut copies.staging) };
        if made != VK_SUCCESS {
            return give_up(copies, "vkCreateBuffer", made);
        }
        let mut needs = VkMemoryRequirements::default();
        unsafe { (dev.get_buffer_memory_requirements)(device, copies.staging, &mut needs) };
        let Some(kind) = staging_type(memory, needs.memoryTypeBits) else {
            return give_up(
                copies,
                "a host-coherent memory type",
                VK_ERROR_FEATURE_NOT_PRESENT,
            );
        };
        let info = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            allocationSize: needs.size,
            memoryTypeIndex: kind,
        };
        let made =
            unsafe { (dev.allocate_memory)(device, &info, std::ptr::null(), &mut copies.memory) };
        if made != VK_SUCCESS {
            return give_up(copies, "vkAllocateMemory", made);
        }
        let bound = unsafe { (dev.bind_buffer_memory)(device, copies.staging, copies.memory, 0) };
        if bound != VK_SUCCESS {
            return give_up(copies, "vkBindBufferMemory", bound);
        }
        let mut mapped: *mut std::ffi::c_void = std::ptr::null_mut();
        let made =
            unsafe { (dev.map_memory)(device, copies.memory, 0, VK_WHOLE_SIZE, 0, &mut mapped) };
        if made != VK_SUCCESS {
            return give_up(copies, "vkMapMemory", made);
        }
        copies.mapped = mapped.cast();
        let info = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
            queueFamilyIndex: copies.queue.family(),
        };
        let made =
            unsafe { (dev.create_command_pool)(device, &info, std::ptr::null(), &mut copies.pool) };
        if made != VK_SUCCESS {
            return give_up(copies, "vkCreateCommandPool", made);
        }
        Ok((copies, clock))
    }

    fn reached(&self) -> Result<u64, VkResult> {
        let mut value = 0;
        let read =
            unsafe { (self.get_semaphore_counter_value)(self.device, self.clock, &mut value) };
        if read == VK_SUCCESS {
            Ok(value)
        } else {
            Err(read)
        }
    }

    fn settle(&mut self, reached: u64) {
        self.ring.settle(reached);
        while self
            .running
            .front()
            .is_some_and(|&(value, _)| value <= reached)
        {
            if let Some((_, cmd)) = self.running.pop_front() {
                self.spare.push(cmd);
            }
        }
    }

    fn room(&mut self, len: u64) -> Result<Result<u64, (VkSemaphore, u64)>, VkResult> {
        let reached = self.reached()?;
        self.settle(reached);
        if let Some(at) = self.ring.room(len) {
            return Ok(Ok(at));
        }
        let Some(oldest) = self.ring.oldest() else {
            return Err(VK_ERROR_OUT_OF_HOST_MEMORY);
        };
        Ok(Err((self.clock, oldest)))
    }

    fn command(&mut self) -> Result<VkCommandBuffer, VkResult> {
        if let Some(cmd) = self.spare.pop() {
            let reset = unsafe { (self.reset_command_buffer)(cmd, 0) };
            return if reset == VK_SUCCESS {
                Ok(cmd)
            } else {
                self.spare.push(cmd);
                Err(reset)
            };
        }
        let info = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: self.pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: 1,
        };
        let mut cmd: VkCommandBuffer = 0;
        let made = unsafe { (self.allocate_command_buffers)(self.device, &info, &mut cmd) };
        if made == VK_SUCCESS {
            Ok(cmd)
        } else {
            Err(made)
        }
    }

    fn record(&self, cmd: VkCommandBuffer, at: u64, regions: &[Region]) -> Result<(), VkResult> {
        let begin = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            pInheritanceInfo: std::ptr::null(),
        };
        let begun = unsafe { (self.begin_command_buffer)(cmd, &begin) };
        if begun != VK_SUCCESS {
            return Err(begun);
        }
        crate::vk::probe::began(cmd, 0);
        let regions = buffer_copies(self.origin, at, regions)?;
        unsafe {
            (self.cmd_copy_buffer)(
                cmd,
                self.staging,
                self.arena,
                regions.len() as u32,
                regions.as_ptr(),
            )
        };
        crate::vk::probe::ending(cmd);
        let ended = unsafe { (self.end_command_buffer)(cmd) };
        if ended == VK_SUCCESS {
            Ok(())
        } else {
            Err(ended)
        }
    }

    fn submit(
        &self,
        cmd: VkCommandBuffer,
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<(), VkResult> {
        let point = |semaphore, value| VkSemaphoreSubmitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            pNext: std::ptr::null(),
            semaphore,
            value,
            stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            deviceIndex: 0,
        };
        let waits: Vec<VkSemaphoreSubmitInfo> = waits
            .iter()
            .map(|&(semaphore, value)| point(semaphore, value))
            .collect();
        let signal = point(self.clock, signal);
        let cmd = VkCommandBufferSubmitInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            pNext: std::ptr::null(),
            commandBuffer: cmd,
            deviceMask: 0,
        };
        let submit = VkSubmitInfo2 {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            pNext: std::ptr::null(),
            flags: 0,
            waitSemaphoreInfoCount: waits.len() as u32,
            pWaitSemaphoreInfos: waits.as_ptr(),
            commandBufferInfoCount: 1,
            pCommandBufferInfos: &cmd,
            signalSemaphoreInfoCount: 1,
            pSignalSemaphoreInfos: &signal,
        };
        let queue = self.queue.lock();
        let sent = unsafe { (self.queue_submit2)(*queue, 1, &submit, VK_NULL_HANDLE) };
        if sent == VK_SUCCESS {
            crate::vk::probe::submitted_batches(*queue, self.queue.family(), self.queue.index(), std::slice::from_ref(&submit));
        }
        drop(queue);
        if sent == VK_SUCCESS {
            Ok(())
        } else {
            Err(sent)
        }
    }

    /// # Safety
    ///
    /// The device still exists, has finished every copy, and is sent no more.
    pub unsafe fn destroy(&mut self) {
        if self.clock == VK_NULL_HANDLE {
            return;
        }
        if self.pool != VK_NULL_HANDLE {
            unsafe { (self.destroy_command_pool)(self.device, self.pool, std::ptr::null()) };
        }
        if self.staging != VK_NULL_HANDLE {
            unsafe { (self.destroy_buffer)(self.device, self.staging, std::ptr::null()) };
        }
        if self.memory != VK_NULL_HANDLE {
            unsafe { (self.free_memory)(self.device, self.memory, std::ptr::null()) };
        }
        unsafe { (self.destroy_semaphore)(self.device, self.clock, std::ptr::null()) };
        self.running.clear();
        self.spare.clear();
        self.pool = VK_NULL_HANDLE;
        self.staging = VK_NULL_HANDLE;
        self.memory = VK_NULL_HANDLE;
        self.mapped = std::ptr::null_mut();
        self.clock = VK_NULL_HANDLE;
    }
}

impl Copies for VkCopies {
    fn budget(&self) -> usize {
        BUDGET
    }

    fn send(
        &mut self,
        staged: &[u8],
        regions: &[Region],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<SendResult, VkResult> {
        if self.clock == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let len = staged.len() as u64;
        let at = match self.room(len)? {
            Ok(at) => at,
            Err((sem, val)) => return Ok(SendResult::Wait(sem, val)),
        };
        // SAFETY: `[at, at + len)` is inside the mapped ring and read by no copy the card runs.
        unsafe {
            std::ptr::copy_nonoverlapping(
                staged.as_ptr(),
                self.mapped.add(at as usize),
                staged.len(),
            )
        };
        let cmd = self.command()?;
        let sent = self
            .record(cmd, at, regions)
            .and_then(|()| self.submit(cmd, waits, signal));
        match sent {
            Ok(()) => {
                self.ring.taken(signal, at, len);
                self.running.push_back((signal, cmd));
                Ok(SendResult::Ok)
            }
            Err(result) => {
                self.spare.push(cmd);
                Err(result)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_lands_at_its_title_address_less_the_buffers_origin() {
        let region = |from, at, len| Region { from, at, len };
        let regions = [
            region(0, 0x40_0000, 0x1000),
            region(0x1000, 0x40_8000, 0x2000),
        ];
        let copies = buffer_copies(0x40_0000, 0x100, &regions).unwrap();
        let got: Vec<(u64, u64, u64)> = copies
            .iter()
            .map(|c| (c.srcOffset, c.dstOffset, c.size))
            .collect();
        assert_eq!(got, [(0x100, 0, 0x1000), (0x1100, 0x8000, 0x2000)]);
        let copies = buffer_copies(0, 0x100, &regions).unwrap();
        assert_eq!(copies[1].dstOffset, 0x40_8000);
        assert_eq!(
            buffer_copies(0x40_0000, 0, &[region(0, 0x3f_f000, 0x1000)]).err(),
            Some(VK_ERROR_INITIALIZATION_FAILED)
        );
    }
}
