//! Title-frame GPU pacer implementing AMD Anti-Lag 2's control law (`radv_anti_lag.c` + `vk_frame_pacer.c`)
//! on standard Vulkan 1.3 + `VK_KHR_calibrated_timestamps`, delimited by **title frames** rather than raw
//! `vkQueuePresentKHR` calls.
//!
//! Mesa 26.3's RADV `VK_AMD_anti_lag` ignores `VK_ANTI_LAG_STAGE_PRESENT_AMD` and delimits frames on every
//! `vkQueuePresentKHR`, instrumenting only queues that receive `vkQueuePresentKHR`. With frame generation active:
//! - AMD FSR FG presents 2× per title frame on compute queue 3, so `graphics_queue` is never instrumented.
//! - NVIDIA DLSS-G on AMD presents 2×–6× per title frame from its pacing thread with no submits between presents,
//!   creating empty frames that wipe `queuing_delay` and stall `vk_frame_pacer`'s 8-frame ringbuffer.
//!
//! While frame generation is active and `display.frame_start = "anti_lag"`, PengVIn turns RADV's pacer off and
//! runs this pacer on `graphics_queue`, closing each frame once per title frame after all title, composition, and
//! frame-generation graphics submissions for that title frame have been submitted.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::null;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use pengvin_probe::Mutex;
use smallvec::SmallVec;

use super::context::VkContext;
use super::ffi::*;

const MAX_FRAMES: usize = 8;
const MAX_SUBMISSIONS: usize = 256;
const MAX_QUERIES: usize = MAX_SUBMISSIONS * 2;
const ONE_MS_NS: u64 = 1_000_000;
const MAX_FRAME_TIME_NS: u64 = 100_000_000; // 10 FPS cap, matching Mesa vk_frame_pacer.c
const RECALIBRATE_INTERVAL_NS: u64 = 8_000_000_000;

/// Fast-path gate checked on every `graphics_queue` submit; false whenever FG is off or `frame_start != AntiLag`.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Singleton GPU pacer initialized lazily when Anti-Lag 2 is first used with frame generation.
static PACER: OnceLock<Option<GpuPacer>> = OnceLock::new();

/// Whether the title-frame GPU pacer is currently active and instrumenting `graphics_queue` submissions.
#[inline]
pub(crate) fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Whether `ctx` has the Vulkan 1.3 + calibrated timestamp capabilities required by the title-frame GPU pacer.
fn supported(ctx: &VkContext) -> bool {
    ctx.extensions.calibrated_timestamps
        && ctx.dev.get_calibrated_timestamps_khr.is_some()
        && super::shown::device_domains(ctx).contains(&VK_TIME_DOMAIN_CLOCK_MONOTONIC_KHR)
        && ctx.host_query_reset
        && ctx.dev.reset_query_pool.is_some()
        && ctx.graphics_timestamp_valid_bits == 64
        && ctx.timestamp_period_ns.is_finite()
        && ctx.timestamp_period_ns > 0.0
}

fn pacer(ctx: &'static VkContext) -> Option<&'static GpuPacer> {
    PACER
        .get_or_init(|| GpuPacer::create(ctx))
        .as_ref()
        .filter(|p| std::ptr::eq(p.ctx, ctx))
}

/// Enable the title-frame GPU pacer if not already active. Returns `true` if active and ready.
fn enable(ctx: &'static VkContext) -> bool {
    if ACTIVE.load(Ordering::Relaxed) {
        return true;
    }
    let Some(p) = pacer(ctx) else {
        return false;
    };
    p.enable()
}

pub(crate) fn disable() {
    if is_active()
        && let Some(Some(p)) = PACER.get()
    {
        p.disable();
    }
}

/// Mark the start of a new title frame (`INPUT` stage): evaluate completed frames, update the Anti-Lag 2
/// control law, and sleep until the calculated deadline (respecting `interval_ns`).
///
/// Returns `true` if handled by the title-frame GPU pacer, `false` if unavailable (caller may fall back).
pub(crate) fn input(ctx: &'static VkContext, interval_ns: u64) -> bool {
    if !enable(ctx) {
        return false;
    }
    let Some(p) = pacer(ctx) else {
        return false;
    };
    p.input_and_sleep(interval_ns)
}

/// Mark the end of the current title frame's `graphics_queue` work (called once per title frame after
/// composition and frame-generation dispatch submits).
pub(crate) fn end_frame(ctx: &'static VkContext) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    if let Some(p) = pacer(ctx) {
        p.end_frame();
    }
}

/// Instrument a `vkQueueSubmit2` on `graphics_queue` when the title-frame GPU pacer is active.
///
/// # Safety
/// Caller must hold `ctx.graphics_queue().lock()` and provide valid Vulkan `submits` and `fence`.
pub(crate) unsafe fn submit2(
    ctx: &VkContext,
    queue: VkQueue,
    submits: &[VkSubmitInfo2],
    fence: VkFence,
) -> VkResult {
    if !submits.is_empty()
        && is_active()
        && let Some(Some(p)) = PACER.get()
        && std::ptr::eq(p.ctx, ctx)
    {
        return unsafe { p.submit2(queue, submits, fence) };
    }
    unsafe { (ctx.dev.queue_submit2)(queue, submits.len() as u32, submits.as_ptr(), fence) }
}

/// Instrument a Vulkan 1.0 `vkQueueSubmit` on `graphics_queue` (used by AMD's FSR FG swapchain callback)
/// by translating `VkSubmitInfo` (+ optional `VkTimelineSemaphoreSubmitInfo`) to `VkSubmitInfo2`.
/// Falls back to `raw_submit` if an unrecognized `pNext` structure is present.
///
/// # Safety
/// Caller must hold `ctx.graphics_queue().lock()` and provide valid `VkSubmitInfo` array and `fence`.
pub(crate) unsafe fn submit1(
    ctx: &VkContext,
    queue: VkQueue,
    count: u32,
    submits: *const VkSubmitInfo,
    fence: VkFence,
    raw_submit: unsafe extern "system" fn(VkQueue, u32, *const c_void, VkFence) -> VkResult,
) -> VkResult {
    if !ACTIVE.load(Ordering::Relaxed) || count == 0 || submits.is_null() {
        return unsafe { raw_submit(queue, count, submits.cast(), fence) };
    }
    let slice = unsafe { std::slice::from_raw_parts(submits, count as usize) };
    let Some(translated) = (unsafe { translate_submit_info(slice) }) else {
        return unsafe { raw_submit(queue, count, submits.cast(), fence) };
    };
    unsafe { submit2(ctx, queue, &translated.submits, fence) }
}

/// Calibrated GPU-to-host clock mapping (identical EMA drift model to Mesa `vk_frame_pacer_calibrate`).
#[derive(Clone, Copy, Debug)]
struct Calibration {
    base_device_ts: u64,
    base_host_ts: u64,
    timestamp_period_ns: f64,
}

impl Calibration {
    fn new(device_ts: u64, host_ts: u64, timestamp_period_ns: f64) -> Self {
        Self {
            base_device_ts: device_ts,
            base_host_ts: host_ts,
            timestamp_period_ns,
        }
    }

    /// Update base timestamps using 25% EMA error correction against predicted GPU tick progression.
    fn update(&mut self, device_ts: u64, host_ts: u64) {
        let elapsed = host_ts.saturating_sub(self.base_host_ts);
        let predicted_delta = (elapsed as f64 / self.timestamp_period_ns) as i128;
        let predicted_device_ts = (self.base_device_ts as i128).wrapping_add(predicted_delta);
        let error = (device_ts as i128).wrapping_sub(predicted_device_ts);
        self.base_host_ts = host_ts;
        self.base_device_ts = predicted_device_ts.wrapping_add(error / 4) as u64;
    }

    /// Convert a GPU device timestamp tick into calibrated host monotonic nanoseconds.
    fn device_to_host_ns(&self, device_ts: u64) -> i64 {
        let delta_ticks = (device_ts as i128).wrapping_sub(self.base_device_ts as i128);
        let delta_ns = (delta_ticks as f64 * self.timestamp_period_ns) as i128;
        (self.base_host_ts as i128).saturating_add(delta_ns) as i64
    }
}

/// Pure Anti-Lag 2 control law matching Mesa 26.3's `radv_anti_lag.c`, isolated for deterministic testing.
#[derive(Clone, Copy, Debug, Default)]
struct Controller {
    avg_frame_time: u64,
    deviation: u64,
    prev_input_begin: u64,
    queuing_delay: i64,
    recalibrate_when: u64,
}

impl Controller {
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Update control state from a completed title frame's measured GPU time and minimum queuing delay.
    fn on_frame(&mut self, frame_time: u64, min_delay: u64) {
        if frame_time > 0 {
            let expected_total = self.queuing_delay + self.avg_frame_time as i64;
            let current_total = min_delay as i64 + frame_time as i64;
            let deviation = (expected_total - current_total).unsigned_abs();
            let diff = deviation as i64 - self.deviation as i64;
            self.deviation = (self.deviation as i64 + diff / 8).max(0) as u64;
            self.avg_frame_time = (self.avg_frame_time + frame_time) / 2;
        }
        self.queuing_delay = -self.queuing_delay / 4 + (min_delay as i64) / 2;
    }

    /// Compute the target inter-input delay in nanoseconds, honoring `interval_ns` (exact cap, 0 = uncapped).
    fn wait_time(&self, interval_ns: u64) -> u64 {
        let slack = self.deviation.min(ONE_MS_NS) as i64;
        let delay = (self.avg_frame_time as i64 + self.queuing_delay - slack).max(0) as u64;
        delay.max(interval_ns)
    }

    /// Advance input pacing to the next title frame at `now` (monotonic ns).
    /// Returns `(next_deadline, should_recalibrate)`.
    fn next_deadline(&mut self, now: u64, interval_ns: u64) -> (u64, bool) {
        let delay = self.wait_time(interval_ns);
        let next_deadline = self.prev_input_begin.saturating_add(delay);
        let should_recalibrate = next_deadline > self.recalibrate_when;
        if should_recalibrate {
            self.recalibrate_when = next_deadline.saturating_add(RECALIBRATE_INTERVAL_NS);
        }
        self.prev_input_begin = now.max(next_deadline);
        (next_deadline, should_recalibrate)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct FrameRecord {
    signal_value: u64,
    pairs: usize,
    incomplete: bool,
}

#[derive(Clone, Copy, Debug)]
struct QuerySlot {
    query_idx: u32,
    submit_ts: u64,
}

struct PacerState {
    enabled: bool,
    frames: VecDeque<FrameRecord>,
    active_frame: Option<FrameRecord>,
    queries: VecDeque<QuerySlot>,
    next_query: u32,
    semaphore_value: u64,
    calibration: Calibration,
}

struct GpuPacer {
    ctx: &'static VkContext,
    _cmd_pool: VkCommandPool,
    query_pool: VkQueryPool,
    cmd_buffers: Vec<VkCommandBuffer>,
    semaphore: VkSemaphore,
    state: Mutex<PacerState>,
    controller: Mutex<Controller>,
    stats: Mutex<TelemetryWindow>,
}

#[derive(Default)]
struct TelemetryWindow {
    started_ns: u64,
    inputs: u64,
    evaluated: u64,
    sleep_ns_sum: u64,
    max_queuing_ns: u64,
}

impl GpuPacer {
    fn create(ctx: &'static VkContext) -> Option<Self> {
        if !supported(ctx) {
            tracing::warn!(
                calibrated = ctx.extensions.calibrated_timestamps,
                host_query_reset = ctx.host_query_reset,
                gfx_ts_bits = ctx.graphics_timestamp_valid_bits,
                period = ctx.timestamp_period_ns,
                "AMD Anti-Lag 2 (title-frame GPU pacer): unavailable on this Vulkan device"
            );
            return None;
        }
        let reset_query_pool = ctx.dev.reset_query_pool?;
        let family = ctx.graphics_queue().family();

        let pool_ci = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: null(),
            flags: 0,
            queueFamilyIndex: family,
        };
        let mut cmd_pool = VK_NULL_HANDLE;
        let res =
            unsafe { (ctx.dev.create_command_pool)(ctx.device, &pool_ci, null(), &mut cmd_pool) };
        if res != VK_SUCCESS {
            tracing::warn!(res, "title-frame GPU pacer: vkCreateCommandPool failed");
            return None;
        }

        let qp_ci = VkQueryPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
            pNext: null(),
            flags: 0,
            queryType: VK_QUERY_TYPE_TIMESTAMP,
            queryCount: MAX_QUERIES as u32,
            pipelineStatistics: 0,
        };
        let mut query_pool = VK_NULL_HANDLE;
        let res =
            unsafe { (ctx.dev.create_query_pool)(ctx.device, &qp_ci, null(), &mut query_pool) };
        if res != VK_SUCCESS {
            unsafe { (ctx.dev.destroy_command_pool)(ctx.device, cmd_pool, null()) };
            tracing::warn!(res, "title-frame GPU pacer: vkCreateQueryPool failed");
            return None;
        }
        unsafe { reset_query_pool(ctx.device, query_pool, 0, MAX_QUERIES as u32) };

        let alloc_info = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: null(),
            commandPool: cmd_pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: MAX_QUERIES as u32,
        };
        let mut cmd_buffers = vec![0usize as VkCommandBuffer; MAX_QUERIES];
        let res = unsafe {
            (ctx.dev.allocate_command_buffers)(ctx.device, &alloc_info, cmd_buffers.as_mut_ptr())
        };
        if res != VK_SUCCESS {
            unsafe {
                (ctx.dev.destroy_query_pool)(ctx.device, query_pool, null());
                (ctx.dev.destroy_command_pool)(ctx.device, cmd_pool, null());
            }
            tracing::warn!(
                res,
                "title-frame GPU pacer: vkAllocateCommandBuffers failed"
            );
            return None;
        }

        let begin_info = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: null(),
            flags: 0,
            pInheritanceInfo: null(),
        };
        for (idx, &cmd) in cmd_buffers.iter().enumerate() {
            let stage = if idx % 2 == 0 {
                VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT
            } else {
                VK_PIPELINE_STAGE_2_BOTTOM_OF_PIPE_BIT
            };
            let ok = unsafe {
                (ctx.dev.begin_command_buffer)(cmd, &begin_info) == VK_SUCCESS && {
                    (ctx.dev.cmd_write_timestamp2)(cmd, stage, query_pool, idx as u32);
                    (ctx.dev.end_command_buffer)(cmd) == VK_SUCCESS
                }
            };
            if !ok {
                unsafe {
                    (ctx.dev.destroy_query_pool)(ctx.device, query_pool, null());
                    (ctx.dev.destroy_command_pool)(ctx.device, cmd_pool, null());
                }
                tracing::warn!(
                    idx,
                    "title-frame GPU pacer: failed to pre-record timestamp command buffer"
                );
                return None;
            }
        }

        let semaphore = match ctx.create_timeline_semaphore(0) {
            Ok(s) => s,
            Err(e) => {
                unsafe {
                    (ctx.dev.destroy_query_pool)(ctx.device, query_pool, null());
                    (ctx.dev.destroy_command_pool)(ctx.device, cmd_pool, null());
                }
                tracing::warn!(
                    ?e,
                    "title-frame GPU pacer: create_timeline_semaphore failed"
                );
                return None;
            }
        };

        let calibration = Calibration::new(0, 0, f64::from(ctx.timestamp_period_ns));
        Some(Self {
            ctx,
            _cmd_pool: cmd_pool,
            query_pool,
            cmd_buffers,
            semaphore,
            state: Mutex::new(PacerState {
                enabled: false,
                frames: VecDeque::with_capacity(MAX_FRAMES),
                active_frame: None,
                queries: VecDeque::with_capacity(MAX_SUBMISSIONS),
                next_query: 0,
                semaphore_value: 0,
                calibration,
            }),
            controller: Mutex::new(Controller::default()),
            stats: Mutex::new(TelemetryWindow::default()),
        })
    }

    fn enable(&self) -> bool {
        let _controller = self.controller.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.enabled {
            return true;
        }
        if !st.queries.is_empty() {
            if !matches!(
                self.ctx
                    .wait_timeline(self.semaphore, st.semaphore_value, 0),
                Ok(true)
            ) {
                return false;
            }
            let Some(reset) = self.ctx.dev.reset_query_pool else {
                return false;
            };
            unsafe { reset(self.ctx.device, self.query_pool, 0, MAX_QUERIES as u32) };
            st.queries.clear();
            st.next_query = 0;
        }
        let Some((dev_ts, host_ts)) = read_calibrated_pair(self.ctx) else {
            return false;
        };
        st.calibration = Calibration::new(dev_ts, host_ts, f64::from(self.ctx.timestamp_period_ns));
        st.active_frame = Some(FrameRecord::default());
        st.enabled = true;
        ACTIVE.store(true, Ordering::Release);
        tracing::info!("AMD Anti-Lag 2: pacing title frames during frame generation");
        true
    }

    fn disable(&self) {
        let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
        self.stop(&mut ctrl);
    }

    fn stop(&self, ctrl: &mut Controller) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        ACTIVE.store(false, Ordering::Release);
        st.enabled = false;
        st.active_frame = None;
        st.frames.clear();
        ctrl.reset();
        *self.stats.lock().unwrap_or_else(|e| e.into_inner()) = TelemetryWindow::default();
    }

    fn end_frame(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.enabled {
            return;
        }
        if let Some(finished) = st.active_frame.take()
            && finished.pairs > 0
        {
            st.frames.push_back(finished);
        }
        if st.frames.len() < MAX_FRAMES {
            st.active_frame = Some(FrameRecord::default());
        }
    }

    unsafe fn submit2(
        &self,
        queue: VkQueue,
        submits: &[VkSubmitInfo2],
        fence: VkFence,
    ) -> VkResult {
        let raw = || unsafe {
            (self.ctx.dev.queue_submit2)(queue, submits.len() as u32, submits.as_ptr(), fence)
        };
        let pairs = submits
            .iter()
            .filter(|s| s.commandBufferInfoCount != 0)
            .count();
        if pairs == 0 {
            return raw();
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut frame) = st.active_frame else {
            drop(st);
            return raw();
        };
        if frame.incomplete
            || frame.pairs + pairs > MAX_SUBMISSIONS / 2
            || st.queries.len() + pairs > MAX_SUBMISSIONS
            || submits.iter().any(|s| s.flags != 0)
        {
            frame.incomplete = true;
            st.active_frame = Some(frame);
            drop(st);
            return raw();
        }

        let signal_value = st.semaphore_value + 1;
        let mut wrapped = SmallVec::<[VkSubmitInfo2; 4]>::from_slice(submits);
        let total = submits
            .iter()
            .map(|s| s.commandBufferInfoCount as usize)
            .sum::<usize>();
        let mut cmds =
            SmallVec::<[VkCommandBufferSubmitInfo; 16]>::with_capacity(total + 2 * pairs);
        let mut next = st.next_query;
        let timestamp = |idx: u32| VkCommandBufferSubmitInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            pNext: null(),
            commandBuffer: self.cmd_buffers[idx as usize],
            deviceMask: 0,
        };
        for batch in wrapped.iter_mut().filter(|s| s.commandBufferInfoCount != 0) {
            let original = unsafe {
                std::slice::from_raw_parts(
                    batch.pCommandBufferInfos,
                    batch.commandBufferInfoCount as usize,
                )
            };
            cmds.push(timestamp(next));
            cmds.extend_from_slice(original);
            cmds.push(timestamp(next + 1));
            next = (next + 2) % MAX_QUERIES as u32;
        }
        let mut remaining = cmds.as_slice();
        for batch in wrapped.iter_mut().filter(|s| s.commandBufferInfoCount != 0) {
            batch.commandBufferInfoCount += 2;
            batch.pCommandBufferInfos = remaining.as_ptr();
            remaining = &remaining[batch.commandBufferInfoCount as usize..];
        }
        let last = wrapped
            .iter_mut()
            .rfind(|s| s.commandBufferInfoCount != 0)
            .unwrap();
        let mut signals = SmallVec::<[VkSemaphoreSubmitInfo; 4]>::new();
        if last.signalSemaphoreInfoCount != 0 {
            signals.extend_from_slice(unsafe {
                std::slice::from_raw_parts(
                    last.pSignalSemaphoreInfos,
                    last.signalSemaphoreInfoCount as usize,
                )
            });
        }
        signals.push(VkSemaphoreSubmitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            pNext: null(),
            semaphore: self.semaphore,
            value: signal_value,
            stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            deviceIndex: 0,
        });
        last.signalSemaphoreInfoCount = signals.len() as u32;
        last.pSignalSemaphoreInfos = signals.as_ptr();
        let submit_ts = crate::frame::monotonic_ns();
        let result = unsafe {
            (self.ctx.dev.queue_submit2)(queue, wrapped.len() as u32, wrapped.as_ptr(), fence)
        };
        if result == VK_SUCCESS {
            for _ in 0..pairs {
                let query_idx = st.next_query;
                st.queries.push_back(QuerySlot {
                    query_idx,
                    submit_ts,
                });
                st.next_query = (query_idx + 2) % MAX_QUERIES as u32;
            }
            st.semaphore_value = signal_value;
            frame.signal_value = signal_value;
            frame.pairs += pairs;
            st.active_frame = Some(frame);
        }
        result
    }

    fn evaluate(&self, ctrl: &mut Controller) -> bool {
        let Some(reset) = self.ctx.dev.reset_query_pool else {
            return false;
        };
        let mut first = true;
        loop {
            let (frame, timeout, calibration, slots) = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if !st.enabled {
                    return false;
                }
                let Some(&frame) = st.frames.front() else {
                    return true;
                };
                let timeout = if first && st.frames.len() >= 2 {
                    MAX_FRAME_TIME_NS
                } else {
                    0
                };
                let slots: SmallVec<[QuerySlot; 32]> =
                    st.queries.iter().take(frame.pairs).copied().collect();
                (frame, timeout, st.calibration, slots)
            };
            match self
                .ctx
                .wait_timeline(self.semaphore, frame.signal_value, timeout)
            {
                Ok(true) => (),
                Ok(false) => return timeout == 0,
                Err(_) => return false,
            }
            first = false;
            let mut gpu_ts = [0u64; MAX_SUBMISSIONS];
            let mut valid = !frame.incomplete;
            let mut start = slots[0].query_idx;
            let mut remaining = &mut gpu_ts[..frame.pairs * 2];
            while !remaining.is_empty() {
                let count = remaining.len().min(MAX_QUERIES - start as usize);
                let (run, rest) = remaining.split_at_mut(count);
                if valid {
                    let result = unsafe {
                        (self.ctx.dev.get_query_pool_results)(
                            self.ctx.device,
                            self.query_pool,
                            start,
                            count as u32,
                            size_of_val(run),
                            run.as_mut_ptr().cast(),
                            size_of::<u64>() as VkDeviceSize,
                            VK_QUERY_RESULT_64_BIT,
                        )
                    };
                    valid = result == VK_SUCCESS;
                }
                unsafe { reset(self.ctx.device, self.query_pool, start, count as u32) };
                remaining = rest;
                start = 0;
            }
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.frames.pop_front();
                st.queries.drain(..frame.pairs);
            }
            if valid
                && let Some((duration, delay)) =
                    compute_frame_metrics(&slots, &gpu_ts[..frame.pairs * 2], &calibration)
            {
                crate::light::pacer(duration, delay);
                ctrl.on_frame(duration, delay);
                let mut stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
                stats.evaluated += 1;
                stats.max_queuing_ns = stats.max_queuing_ns.max(delay);
            }
        }
    }

    fn input_and_sleep(&self, interval_ns: u64) -> bool {
        let (next_deadline, snap) = {
            let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            if !self.evaluate(&mut ctrl) {
                self.stop(&mut ctrl);
                return false;
            }
            let now = crate::frame::monotonic_ns();
            let (deadline, recal) = ctrl.next_deadline(now, interval_ns);
            if recal && let Some((dev_ts, host_ts)) = read_calibrated_pair(self.ctx) {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.calibration.update(dev_ts, host_ts);
            }
            (deadline, *ctrl)
        };

        let before_sleep = crate::frame::monotonic_ns();
        crate::pacing::sleep_until(next_deadline);
        let after_sleep = crate::frame::monotonic_ns();
        let slept_ns = after_sleep.saturating_sub(before_sleep);

        let mut stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
        if stats.started_ns == 0 {
            stats.started_ns = after_sleep;
        }
        stats.inputs += 1;
        stats.sleep_ns_sum = stats.sleep_ns_sum.saturating_add(slept_ns);
        let elapsed_ns = after_sleep.saturating_sub(stats.started_ns);
        if elapsed_ns >= 5_000_000_000 && stats.evaluated > 0 {
            let avg_sleep_ms = (stats.sleep_ns_sum as f64 / stats.inputs as f64) / 1e6;
            tracing::debug!(
                evaluated = stats.evaluated,
                avg_gpu_ms = format!("{:.2}", snap.avg_frame_time as f64 / 1e6),
                queuing_delay_ms = format!("{:.2}", snap.queuing_delay as f64 / 1e6),
                max_min_delay_ms = format!("{:.2}", stats.max_queuing_ns as f64 / 1e6),
                deviation_ms = format!("{:.2}", snap.deviation as f64 / 1e6),
                avg_sleep_ms = format!("{:.2}", avg_sleep_ms),
                "AMD Anti-Lag 2 (title-frame GPU pacer): 5s summary"
            );
            stats.started_ns = after_sleep;
            stats.inputs = 0;
            stats.evaluated = 0;
            stats.sleep_ns_sum = 0;
            stats.max_queuing_ns = 0;
        }
        true
    }
}

fn read_calibrated_pair(ctx: &VkContext) -> Option<(u64, u64)> {
    let get = ctx.dev.get_calibrated_timestamps_khr?;
    let infos = [
        VkCalibratedTimestampInfoKHR {
            sType: VK_STRUCTURE_TYPE_CALIBRATED_TIMESTAMP_INFO_KHR,
            pNext: null(),
            timeDomain: VK_TIME_DOMAIN_DEVICE_KHR,
        },
        VkCalibratedTimestampInfoKHR {
            sType: VK_STRUCTURE_TYPE_CALIBRATED_TIMESTAMP_INFO_KHR,
            pNext: null(),
            timeDomain: VK_TIME_DOMAIN_CLOCK_MONOTONIC_KHR,
        },
    ];
    let mut ts = [0u64; 2];
    let mut deviation = 0u64;
    let res = unsafe {
        get(
            ctx.device,
            2,
            infos.as_ptr(),
            ts.as_mut_ptr(),
            &mut deviation,
        )
    };
    (res == VK_SUCCESS && deviation <= super::shown::CALIBRATED_MOST).then_some((ts[0], ts[1]))
}

fn compute_frame_metrics(
    slots: &[QuerySlot],
    gpu_ts: &[u64],
    calibration: &Calibration,
) -> Option<(u64, u64)> {
    let mut intervals = SmallVec::<[(u64, u64); 32]>::with_capacity(slots.len());
    let mut min_delay = i64::MAX;

    for (slot, ts_pair) in slots.iter().zip(gpu_ts.as_chunks::<2>().0.iter()) {
        let begin_gpu = ts_pair[0];
        let end_gpu = ts_pair[1];
        if end_gpu > begin_gpu {
            intervals.push((begin_gpu, end_gpu));
        }

        let begin_host_ns = calibration.device_to_host_ns(begin_gpu);
        let submission_delay = begin_host_ns.saturating_sub(slot.submit_ts as i64);
        min_delay = min_delay.min(submission_delay);
    }

    if intervals.is_empty() {
        return None;
    }

    intervals.sort_unstable_by_key(|&(start, _)| start);
    let mut busy_ticks = 0u64;
    let (mut cur_start, mut cur_end) = intervals[0];
    for &(start, end) in &intervals[1..] {
        if start <= cur_end {
            cur_end = cur_end.max(end);
        } else {
            busy_ticks = busy_ticks.saturating_add(cur_end - cur_start);
            cur_start = start;
            cur_end = end;
        }
    }
    busy_ticks = busy_ticks.saturating_add(cur_end - cur_start);

    let frame_time = ((busy_ticks as f64) * calibration.timestamp_period_ns) as u64;
    Some((
        frame_time.min(MAX_FRAME_TIME_NS),
        (min_delay.max(0) as u64).min(MAX_FRAME_TIME_NS),
    ))
}

/// Owned backing storage for a `VkSubmitInfo` → `VkSubmitInfo2` translation.
struct TranslatedSubmits {
    submits: Vec<VkSubmitInfo2>,
    _waits: Vec<Vec<VkSemaphoreSubmitInfo>>,
    _cmds: Vec<Vec<VkCommandBufferSubmitInfo>>,
    _signals: Vec<Vec<VkSemaphoreSubmitInfo>>,
}

#[repr(C)]
struct BaseInStructure {
    s_type: VkStructureType,
    p_next: *const c_void,
}

/// Translate Vulkan 1.0 `VkSubmitInfo` batches into `VkSubmitInfo2`.
/// Supports optional `VkTimelineSemaphoreSubmitInfo` in `pNext`; returns `None` if an unknown `pNext`
/// struct is present so the caller can fall back safely to raw `vkQueueSubmit`.
unsafe fn translate_submit_info(submits: &[VkSubmitInfo]) -> Option<TranslatedSubmits> {
    let mut out_submits = Vec::with_capacity(submits.len());
    let mut out_waits = Vec::with_capacity(submits.len());
    let mut out_cmds = Vec::with_capacity(submits.len());
    let mut out_signals = Vec::with_capacity(submits.len());

    for s in submits {
        let mut timeline: Option<&VkTimelineSemaphoreSubmitInfo> = None;
        let mut next = s.pNext;
        while !next.is_null() {
            // SAFETY: caller provides a valid Vulkan pNext chain.
            let base = unsafe { &*next.cast::<BaseInStructure>() };
            if base.s_type == VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO {
                // SAFETY: sType matched VkTimelineSemaphoreSubmitInfo.
                timeline = Some(unsafe { &*next.cast::<VkTimelineSemaphoreSubmitInfo>() });
                next = base.p_next;
            } else {
                return None;
            }
        }

        let wait_vals = timeline
            .filter(|t| t.waitSemaphoreValueCount > 0 && !t.pWaitSemaphoreValues.is_null())
            .map(|t| unsafe {
                std::slice::from_raw_parts(
                    t.pWaitSemaphoreValues,
                    t.waitSemaphoreValueCount as usize,
                )
            });
        let sig_vals = timeline
            .filter(|t| t.signalSemaphoreValueCount > 0 && !t.pSignalSemaphoreValues.is_null())
            .map(|t| unsafe {
                std::slice::from_raw_parts(
                    t.pSignalSemaphoreValues,
                    t.signalSemaphoreValueCount as usize,
                )
            });

        let mut waits = Vec::with_capacity(s.waitSemaphoreCount as usize);
        if s.waitSemaphoreCount > 0 {
            if s.pWaitSemaphores.is_null() || s.pWaitDstStageMask.is_null() {
                return None;
            }
            let sems = unsafe {
                std::slice::from_raw_parts(s.pWaitSemaphores, s.waitSemaphoreCount as usize)
            };
            let stages = unsafe {
                std::slice::from_raw_parts(s.pWaitDstStageMask, s.waitSemaphoreCount as usize)
            };
            for (i, &semaphore) in sems.iter().enumerate() {
                waits.push(VkSemaphoreSubmitInfo {
                    sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
                    pNext: null(),
                    semaphore,
                    value: wait_vals.and_then(|v| v.get(i).copied()).unwrap_or(0),
                    stageMask: u64::from(stages[i]),
                    deviceIndex: 0,
                });
            }
        }

        let mut cmds = Vec::with_capacity(s.commandBufferCount as usize);
        if s.commandBufferCount > 0 {
            if s.pCommandBuffers.is_null() {
                return None;
            }
            let cbs = unsafe {
                std::slice::from_raw_parts(s.pCommandBuffers, s.commandBufferCount as usize)
            };
            for &cb in cbs {
                cmds.push(VkCommandBufferSubmitInfo {
                    sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
                    pNext: null(),
                    commandBuffer: cb,
                    deviceMask: 0,
                });
            }
        }

        let mut signals = Vec::with_capacity(s.signalSemaphoreCount as usize);
        if s.signalSemaphoreCount > 0 {
            if s.pSignalSemaphores.is_null() {
                return None;
            }
            let sems = unsafe {
                std::slice::from_raw_parts(s.pSignalSemaphores, s.signalSemaphoreCount as usize)
            };
            for (i, &semaphore) in sems.iter().enumerate() {
                signals.push(VkSemaphoreSubmitInfo {
                    sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
                    pNext: null(),
                    semaphore,
                    value: sig_vals.and_then(|v| v.get(i).copied()).unwrap_or(0),
                    stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    deviceIndex: 0,
                });
            }
        }

        out_submits.push(VkSubmitInfo2 {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            pNext: null(),
            flags: 0,
            waitSemaphoreInfoCount: waits.len() as u32,
            pWaitSemaphoreInfos: if waits.is_empty() {
                null()
            } else {
                waits.as_ptr()
            },
            commandBufferInfoCount: cmds.len() as u32,
            pCommandBufferInfos: if cmds.is_empty() {
                null()
            } else {
                cmds.as_ptr()
            },
            signalSemaphoreInfoCount: signals.len() as u32,
            pSignalSemaphoreInfos: if signals.is_empty() {
                null()
            } else {
                signals.as_ptr()
            },
        });
        out_waits.push(waits);
        out_cmds.push(cmds);
        out_signals.push(signals);
    }

    Some(TranslatedSubmits {
        submits: out_submits,
        _waits: out_waits,
        _cmds: out_cmds,
        _signals: out_signals,
    })
}

#[cfg(test)]
mod tests;
