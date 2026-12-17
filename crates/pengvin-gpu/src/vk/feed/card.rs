
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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

/// The feed's copies to the card. With `PENGVIN_COPY_THREAD=1` the batches go
/// on the copy queue's own FIFO thread ([`copy_worker`], spawned on first use
/// and joined by [`VkCopies::destroy`]); unset/`0` they are recorded and sent
/// on the submitting thread, exactly as before the port.
pub struct VkCopies {
    inner: Arc<Mutex<VkCopiesInner>>,
    worker: Option<CopyWorker>,
    /// A batch the worker failed (or its channel went away): later sends are
    /// refused with `VK_ERROR_DEVICE_LOST` rather than leaving a silent hole
    /// in the byte order.
    poisoned: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    /// Spawning the worker failed once: copies stay synchronous for the run.
    sync_fallback: bool,
}

struct VkCopiesInner {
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
    cmd_fill_buffer: PFN_vkCmdFillBuffer,
    queue_submit2: PFN_vkQueueSubmit2,
    get_semaphore_counter_value: PFN_vkGetSemaphoreCounterValue,
    wait_semaphores: PFN_vkWaitSemaphores,
}

// SAFETY: the mapped staging memory is written only under this mutex (the
// feed's lock on the synchronous path, the copy worker's lock otherwise).
unsafe impl Send for VkCopiesInner {}

/// One batch of the feed's copies, handed to the copy queue's thread: the
/// staged bytes (owned: the feed's batch is dropped once handed over), the
/// regions into the card buffer, the waits the submission carries, and the
/// timeline value its signal raises. Jobs are taken in the order given, so
/// the copy queue's signals rise exactly as on the submitting thread; the
/// values themselves are still assigned by the feed under its lock (its
/// `*value + 1` per batch), and a submission told to wait for one may be sent
/// before the worker signals it, which a timeline semaphore allows.
struct CopyJob {
    staged: Vec<u8>,
    regions: Vec<Region>,
    waits: Vec<(VkSemaphore, u64)>,
    signal: u64,
}

/// The copy queue's thread: `jobs` goes to it once started; the handle is
/// taken and joined by [`VkCopies::destroy`].
struct CopyWorker {
    jobs: std::sync::mpsc::SyncSender<CopyJob>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// How many batches may queue ahead of the worker before the submitting
/// thread blocks on the channel (backpressure in place of the ring's `Wait`
/// answer, which the feed then never sees): at the 16 MiB batch budget that
/// bounds queued staged bytes to about 64 MiB.
const COPY_QUEUE_DEPTH: usize = 4;

/// `PENGVIN_COPY_THREAD`: unset, `0`, or anything but `1` keeps copies on the
/// submitting thread; `1` sends them on the copy queue's own FIFO thread,
/// each batch as soon as the feed has staged it, so the queue runs while the
/// next batch is still being staged (the heapfeed streaming of yotikz Y3,
/// `38b138d`, at PengVIn's batch granularity: `Batch::staged` is owned per
/// batch here, where yotikz streamed per copy out of its upload ring).
/// Read once.
fn copy_thread_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| copy_thread_value(std::env::var("PENGVIN_COPY_THREAD").ok().as_deref()))
}

/// The thread gate's value for an env string (`None`: unset): on only for `1`.
fn copy_thread_value(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

fn lock_inner(inner: &Mutex<VkCopiesInner>) -> std::sync::MutexGuard<'_, VkCopiesInner> {
    inner.lock().unwrap_or_else(|e| e.into_inner())
}

/// Block until `sem` reaches `val`, in bounded waits (no spin-wait hot loop):
/// each wait blocks in the driver for up to a second, and shutdown is
/// re-checked between waits so [`VkCopies::destroy`] can end the thread.
/// False only when shut down before the value was reached.
fn wait_value(
    inner: &Mutex<VkCopiesInner>,
    sem: VkSemaphore,
    val: u64,
    shutdown: &AtomicBool,
) -> bool {
    let (device, wait_semaphores, counter) = {
        let inner = lock_inner(inner);
        (
            inner.device,
            inner.wait_semaphores,
            inner.get_semaphore_counter_value,
        )
    };
    loop {
        let info = VkSemaphoreWaitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            semaphoreCount: 1,
            pSemaphores: &sem,
            pValues: &val,
        };
        // SAFETY: our device and timeline semaphore.
        let waited = unsafe { wait_semaphores(device, &info, 1_000_000_000) };
        if waited == VK_SUCCESS {
            return true;
        }
        let mut reached = 0;
        if unsafe { counter(device, sem, &mut reached) } == VK_SUCCESS && reached >= val {
            return true;
        }
        if shutdown.load(Ordering::Acquire) {
            return false;
        }
    }
}

/// The copy queue's thread: batches one after another, in the order given,
/// until the channel ends. It takes only the copies' own lock, never the
/// feed's: a flush blocked on the bounded channel holds the feed's lock while
/// this thread drains the channel independently. A failed batch poisons the
/// queue and ends the thread; the submitting thread then refuses later
/// copies instead of silently reordering around the hole.
fn copy_worker(
    jobs: std::sync::mpsc::Receiver<CopyJob>,
    inner: Arc<Mutex<VkCopiesInner>>,
    poisoned: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
) {
    while let Ok(job) = jobs.recv() {
        let result = loop {
            let sent = lock_inner(&inner).send_now(&job.staged, &job.regions, &job.waits, job.signal);
            match sent {
                Ok(SendResult::Ok) => break Ok(()),
                Ok(SendResult::Wait(sem, val)) => {
                    if wait_value(&inner, sem, val, &shutdown) {
                        continue;
                    }
                    break Err(VK_ERROR_DEVICE_LOST);
                }
                Err(result) => break Err(result),
            }
        };
        if let Err(result) = result {
            poisoned.store(true, Ordering::Release);
            tracing::error!(result, signal = job.signal, "vk copies: the copy queue thread failed a batch; later copies are refused");
            return;
        }
    }
}

/// `PENGVIN_COPY_RUNS_SGS` (see `vk::arena`): unset (or anything but `0`)
/// joins continuing copies in [`buffer_copies`]; `0` keeps the regions in the
/// order and count the feed staged them. Read once.
fn copy_runs_sgs_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| copy_runs_sgs_value(std::env::var("PENGVIN_COPY_RUNS_SGS").ok().as_deref()))
}

/// The gate's value for an env string (`None`: unset): on unless `0`.
fn copy_runs_sgs_value(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

/// Joined continuations (yotikz Y2 `joined()`, adapted): copies sorted by
/// destination, a copy that goes on where the previous ends in both buffers
/// merged into it. A batch's destinations are disjoint (the feed's `stage`
/// never stages two regions of one copy over the same card bytes), so sorting
/// cannot change which bytes land where; merging only removes driver calls.
fn joined_buffer_copies(copies: &mut Vec<VkBufferCopy>) {
    copies.sort_unstable_by_key(|c| (c.dstOffset, c.srcOffset));
    let mut merged: Vec<VkBufferCopy> = Vec::with_capacity(copies.len());
    for c in copies.iter() {
        if let Some(last) = merged.last_mut()
            && last.srcOffset + last.size == c.srcOffset
            && last.dstOffset + last.size == c.dstOffset
        {
            last.size += c.size;
            continue;
        }
        merged.push(*c);
    }
    *copies = merged;
}

fn buffer_copies(origin: u64, at: u64, regions: &[Region]) -> Result<Vec<VkBufferCopy>, VkResult> {
    let mut copies: Vec<VkBufferCopy> = regions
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
        .collect::<Result<Vec<VkBufferCopy>, VkResult>>()?;
    if copy_runs_sgs_on() {
        joined_buffer_copies(&mut copies);
    }
    Ok(copies)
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
        let mut copies = VkCopiesInner {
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
            cmd_fill_buffer: dev.cmd_fill_buffer,
            queue_submit2: dev.queue_submit2,
            get_semaphore_counter_value: dev.get_semaphore_counter_value,
            wait_semaphores: dev.wait_semaphores,
        };
        let give_up = |mut copies: VkCopiesInner, call, result| {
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
        crate::footprint::site(crate::footprint::Site::FeedCopies);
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
        Ok((
            Self {
                inner: Arc::new(Mutex::new(copies)),
                worker: None,
                poisoned: Arc::new(AtomicBool::new(false)),
                shutdown: Arc::new(AtomicBool::new(false)),
                sync_fallback: false,
            },
            clock,
        ))
    }

    /// Ends the copy queue's thread, if started, and joins it: the sender is
    /// dropped so it drains what it was given, and the shutdown flag bounds
    /// a ring wait it is stuck in.
    fn stop_worker(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(mut worker) = self.worker.take() {
            if let Some(handle) = worker.handle.take() {
                drop(worker);
                let _ = handle.join();
            }
        }
    }

    /// # Safety
    ///
    /// The device still exists, has finished every copy, and is sent no more.
    /// The copy queue's thread, if started, is ended and joined first.
    pub unsafe fn destroy(&mut self) {
        self.stop_worker();
        // SAFETY: as [`VkCopiesInner::destroy`]; the worker is joined above,
        // so nothing else touches the inner state.
        unsafe { lock_inner(&self.inner).destroy() };
    }
}

impl VkCopiesInner {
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

    fn record(
        &self,
        cmd: VkCommandBuffer,
        at: u64,
        regions: &[Region],
        zeros: &[(u64, u64)],
    ) -> Result<(), VkResult> {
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
        for &(dst, len) in zeros {
            let dst = dst
                .checked_sub(self.origin)
                .ok_or(VK_ERROR_INITIALIZATION_FAILED)?;
            unsafe { (self.cmd_fill_buffer)(cmd, self.arena, dst, len, 0) };
        }
        if !regions.is_empty() {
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
        }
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
        zeros: &[(u64, u64)],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<SendResult, VkResult> {
        // Unset/`0`: the synchronous path on this thread, as before the port.
        if !copy_thread_on() || self.sync_fallback {
            return lock_inner(&self.inner).send_now(staged, regions, waits, signal);
        }
        if self.poisoned.load(Ordering::Acquire) {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        if self.worker.is_none() {
            match self.start_worker() {
                Ok(()) => {}
                Err(error) => {
                    // No thread to be had: stay synchronous for the run,
                    // said once here rather than per batch.
                    tracing::warn!(error = %error, "vk copies: no copy queue thread; copies stay on the submitting thread");
                    self.sync_fallback = true;
                    return lock_inner(&self.inner).send_now(staged, regions, waits, signal);
                }
            }
        }
        let job = CopyJob {
            staged: staged.to_vec(),
            regions: regions.to_vec(),
            waits: waits.to_vec(),
            signal,
        };
        match self.worker.as_ref().expect("started above").jobs.send(job) {
            // The ring's `Wait` answer is the worker's to block on now, not
            // the feed's: this batch's signal value is handed over in order.
            Ok(()) => Ok(SendResult::Ok),
            Err(_) => {
                self.poisoned.store(true, Ordering::Release);
                Err(VK_ERROR_DEVICE_LOST)
            }
        }
    }
}

impl VkCopies {
    /// Spawns the copy queue's thread on first enabled use. On error
    /// `worker` stays unset and the caller falls back to the synchronous
    /// path.
    fn start_worker(&mut self) -> std::io::Result<()> {
        let (jobs, given) = std::sync::mpsc::sync_channel(COPY_QUEUE_DEPTH);
        let inner = self.inner.clone();
        let poisoned = self.poisoned.clone();
        let shutdown = self.shutdown.clone();
        let handle = std::thread::Builder::new()
            .name("pengvin copy queue".into())
            .spawn(move || copy_worker(given, inner, poisoned, shutdown))?;
        tracing::info!("vk copies: batches go on the copy queue thread (PENGVIN_COPY_THREAD=1)");
        self.worker = Some(CopyWorker {
            jobs,
            handle: Some(handle),
        });
        Ok(())
    }
}

impl VkCopiesInner {
    fn send_now(
        &mut self,
        staged: &[u8],
        regions: &[Region],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
        zeros: &[(u64, u64)],
    ) -> Result<SendResult, VkResult> {
        if self.clock == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let len = staged.len() as u64;
        let at = if len == 0 {
            let reached = self.reached()?;
            self.settle(reached);
            0
        } else {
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
            at
        };
        let cmd = self.command()?;
        let sent = self
            .record(cmd, at, regions, zeros)
            .and_then(|()| self.submit(cmd, waits, signal));
        match sent {
            Ok(()) => {
                if len != 0 {
                    self.ring.taken(signal, at, len);
                }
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

    #[test]
    fn joined_buffer_copies_merge_only_continuations() {
        let region = |src, dst, size| VkBufferCopy {
            srcOffset: src,
            dstOffset: dst,
            size,
        };
        // In destination order: [0]+[1] join, [2] starts after a source gap,
        // [3]+[4] join. Fed shuffled: sorting by destination restores it.
        let mut copies = vec![
            region(0x300, 0x1200, 0x100),
            region(0x100, 0x1100, 0x100),
            region(0x80, 0x2080, 0x80),
            region(0x0, 0x1000, 0x100),
            region(0x0, 0x2000, 0x80),
        ];
        joined_buffer_copies(&mut copies);
        let got: Vec<(u64, u64, u64)> = copies
            .iter()
            .map(|c| (c.srcOffset, c.dstOffset, c.size))
            .collect();
        assert_eq!(
            got,
            [
                (0x0, 0x1000, 0x200),
                (0x300, 0x1200, 0x100),
                (0x0, 0x2000, 0x100),
            ]
        );
    }

    #[test]
    fn copy_thread_gate_is_opt_in() {
        assert!(!copy_thread_value(None));
        assert!(!copy_thread_value(Some("0")));
        assert!(!copy_thread_value(Some("")));
        assert!(copy_thread_value(Some("1")));
        assert!(copy_thread_value(Some(" 1 ")));
    }

    #[test]
    fn copy_runs_sgs_gate_defaults_on() {
        assert!(copy_runs_sgs_value(None));
        assert!(copy_runs_sgs_value(Some("1")));
        assert!(!copy_runs_sgs_value(Some("0")));
        assert!(!copy_runs_sgs_value(Some(" 0 ")));
    }
}
