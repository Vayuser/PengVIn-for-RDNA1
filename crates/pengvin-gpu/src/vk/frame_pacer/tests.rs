use super::*;

const MS: u64 = 1_000_000;

/// Simulated single-GPU FIFO pipeline comparing latency & throughput across pacing modes under Frame Generation.
#[derive(Debug)]
struct SimResult {
    avg_queuing_delay_ms: f64,
    p95_queuing_delay_ms: f64,
    avg_input_to_gpu_done_ms: f64,
    gpu_utilization: f64,
    avg_title_fps: f64,
}

#[derive(Clone, Copy)]
enum SimMode {
    /// Current `main` behavior with FG on: Anti-Lag 2 off, CPU runs up to `max_in_flight` frames ahead.
    Unpaced { max_in_flight: usize },
    /// Mesa 26.3 RADV `vk_frame_pacer` with FG: extra `fg_multiplier - 1` empty presents per title frame.
    RadvBrokenUnderFg {
        fg_multiplier: usize,
        max_in_flight: usize,
    },
    /// PengVIn `TitleFramePacer`: exact title-frame boundary including FG GPU work.
    TitleFramePacer { interval_ns: u64 },
}

fn simulate_gpu_bound_fg(
    mode: SimMode,
    frames: usize,
    cpu_work_ns: u64,
    gpu_work_fn: impl Fn(usize) -> u64,
) -> SimResult {
    let mut ctrl = Controller::default();
    let mut cpu_now: u64 = 0;
    let mut gpu_free_at: u64 = 0;
    let mut in_flight: VecDeque<(u64, u64, u64)> = VecDeque::new(); // (gpu_done, gpu_dur, queuing_delay)

    let mut queuing_delays = Vec::with_capacity(frames);
    let mut input_to_done = Vec::with_capacity(frames);
    let mut total_gpu_busy: u64 = 0;
    let first_gpu_start = cpu_work_ns;

    for i in 0..frames {
        match mode {
            SimMode::Unpaced { max_in_flight } => {
                while in_flight.len() >= max_in_flight {
                    let (done, _, _) = in_flight.pop_front().unwrap();
                    cpu_now = cpu_now.max(done);
                }
            }
            SimMode::RadvBrokenUnderFg {
                fg_multiplier,
                max_in_flight,
            } => {
                // Drain completed frames, injecting `fg_multiplier - 1` empty presents after each real frame.
                while let Some(&(done, dur, qd)) = in_flight.front() {
                    if done <= cpu_now || in_flight.len() >= max_in_flight {
                        in_flight.pop_front();
                        cpu_now = cpu_now.max(done);
                        ctrl.on_frame(dur, qd);
                        for _ in 1..fg_multiplier {
                            ctrl.on_frame(0, 0);
                        }
                    } else {
                        break;
                    }
                }
                let (deadline, _) = ctrl.next_deadline(cpu_now, 0);
                cpu_now = cpu_now.max(deadline);
            }
            SimMode::TitleFramePacer { interval_ns } => {
                while let Some(&(done, dur, qd)) = in_flight.front() {
                    if done <= cpu_now || in_flight.len() >= 2 {
                        in_flight.pop_front();
                        cpu_now = cpu_now.max(done);
                        ctrl.on_frame(dur, qd);
                    } else {
                        break;
                    }
                }
                let (deadline, _) = ctrl.next_deadline(cpu_now, interval_ns);
                cpu_now = cpu_now.max(deadline);
            }
        }

        let input_ts = cpu_now;
        let submit_ts = input_ts + cpu_work_ns;
        cpu_now = submit_ts;

        let gpu_start = gpu_free_at.max(submit_ts);
        let gpu_dur = gpu_work_fn(i);
        let gpu_done = gpu_start + gpu_dur;
        let queuing_delay = gpu_start - submit_ts;
        gpu_free_at = gpu_done;
        total_gpu_busy += gpu_dur;

        in_flight.push_back((gpu_done, gpu_dur, queuing_delay));

        // Discard 10-frame warmup from steady-state stats.
        if i >= 10 {
            queuing_delays.push(queuing_delay);
            input_to_done.push(gpu_done - input_ts);
        }
    }

    let mut sorted = queuing_delays.clone();
    sorted.sort_unstable();
    let p95 = sorted[(sorted.len() * 95) / 100];
    let avg_qd = queuing_delays.iter().sum::<u64>() as f64 / queuing_delays.len() as f64 / 1e6;
    let avg_i2d = input_to_done.iter().sum::<u64>() as f64 / input_to_done.len() as f64 / 1e6;
    let span = gpu_free_at.saturating_sub(first_gpu_start).max(1);
    let gpu_util = total_gpu_busy as f64 / span as f64;
    let avg_fps = (frames as f64 * 1e9) / span as f64;

    SimResult {
        avg_queuing_delay_ms: avg_qd,
        p95_queuing_delay_ms: p95 as f64 / 1e6,
        avg_input_to_gpu_done_ms: avg_i2d,
        gpu_utilization: gpu_util,
        avg_title_fps: avg_fps,
    }
}

#[test]
fn controller_matches_radv_anti_lag_formula() {
    let mut c = Controller::default();
    // Frame 1: 16 ms GPU, 10 ms queuing delay
    c.on_frame(16 * MS, 10 * MS);
    assert_eq!(c.avg_frame_time, 8 * MS);
    assert_eq!(c.queuing_delay, 5 * MS as i64);
    assert_eq!(c.deviation, 3_250_000); // |0 - 26ms| / 8 = 3.25ms

    // Wait time subtracts min(deviation, 1ms): 8ms + 5ms - 1ms = 12ms
    assert_eq!(c.wait_time(0), 12 * MS);
    // Cap overrides when larger than GPU delay
    assert_eq!(c.wait_time(22_222_000), 22_222_000);
}

#[test]
fn comparison_title_frame_pacer_eliminates_gpu_queue_latency_under_framegen_without_losing_fps() {
    // GPU-bound scenario with FG active: 14ms title render + 2ms FG = 16ms GPU, 5ms CPU per title frame.
    let unpaced = simulate_gpu_bound_fg(SimMode::Unpaced { max_in_flight: 3 }, 80, 5 * MS, |_| {
        16 * MS
    });
    let radv_broken = simulate_gpu_bound_fg(
        SimMode::RadvBrokenUnderFg {
            fg_multiplier: 2,
            max_in_flight: 3,
        },
        80,
        5 * MS,
        |_| 16 * MS,
    );
    let pacer = simulate_gpu_bound_fg(
        SimMode::TitleFramePacer { interval_ns: 0 },
        80,
        5 * MS,
        |_| 16 * MS,
    );

    // Unpaced queues ~2 full frames ahead (~27ms queuing delay).
    assert!(
        unpaced.avg_queuing_delay_ms > 20.0,
        "expected unpaced backlog, got {unpaced:?}"
    );
    // RADV under 2x FG has its queuing_delay repeatedly erased by empty presents, leaving >5ms backlog.
    assert!(
        radv_broken.avg_queuing_delay_ms > pacer.avg_queuing_delay_ms + 3.0,
        "expected RADV broken under 2x FG to have worse queuing delay than TitleFramePacer"
    );
    // TitleFramePacer converges to radv_anti_lag.c's exact fixed point (~2.5ms safety buffer for 1ms slack)
    // while preserving 100% GPU utilization (no FPS loss) and cutting >24ms of latency vs unpaced.
    assert!(
        pacer.avg_queuing_delay_ms < 3.0,
        "expected ~2.5ms fixed-point queuing delay, got {pacer:?}"
    );
    assert!(
        pacer.p95_queuing_delay_ms < 3.5,
        "expected low p95 queuing delay, got {pacer:?}"
    );
    assert!(
        pacer.gpu_utilization > 0.98,
        "expected full GPU utilization, got {pacer:?}"
    );
    assert!(
        pacer.avg_input_to_gpu_done_ms < unpaced.avg_input_to_gpu_done_ms - 20.0,
        "expected >20ms input-to-GPU-done latency reduction vs unpaced"
    );
}

#[test]
fn comparison_fractional_frame_interval_45fps_fg_stays_exact_and_low_latency() {
    // 22.222 ms = 45.00045 title FPS (90 shown FPS at 2x FG), GPU takes 15ms, CPU takes 4ms.
    let interval = 22_222_000;
    let pacer = simulate_gpu_bound_fg(
        SimMode::TitleFramePacer {
            interval_ns: interval,
        },
        80,
        4 * MS,
        |_| 15 * MS,
    );

    assert!(
        pacer.avg_queuing_delay_ms < 0.5,
        "expected zero GPU backlog under cap, got {pacer:?}"
    );
    assert!(
        (pacer.avg_title_fps - 45.0).abs() < 1.0,
        "expected ~45 title FPS, got {pacer:?}"
    );
}

#[test]
fn handles_gpu_frametime_spike_and_recovers_cleanly() {
    // 16ms steady -> 26ms spike for 15 frames -> back to 16ms steady.
    let pacer = simulate_gpu_bound_fg(
        SimMode::TitleFramePacer { interval_ns: 0 },
        100,
        5 * MS,
        |i| {
            if (30..45).contains(&i) {
                26 * MS
            } else {
                16 * MS
            }
        },
    );
    assert!(
        pacer.avg_queuing_delay_ms < 4.0,
        "expected fast recovery from GPU spike, got {pacer:?}"
    );
    assert!(
        pacer.gpu_utilization > 0.96,
        "expected high GPU utilization across spike, got {pacer:?}"
    );
}

#[test]
fn compute_frame_metrics_excludes_idle_bubbles_between_submits() {
    // 1 tick = 1 ns for simplicity.
    let cal = Calibration::new(0, 0, 1.0);
    // Submit 1 (title render): [0ms .. 44ms], submitted at 0ms -> 0ms delay
    // Idle bubble (acquire wait): [44ms .. 50ms] (6ms idle!)
    // Submit 2 (FSR FG compose): [50ms .. 53ms], submitted at 44ms -> 6ms wait
    let slots = [
        QuerySlot {
            query_idx: 0,
            submit_ts: 0,
        },
        QuerySlot {
            query_idx: 2,
            submit_ts: 44 * MS,
        },
    ];
    let gpu_ts = [0, 44 * MS, 50 * MS, 53 * MS];
    let (frame_time, min_delay) = compute_frame_metrics(&slots, &gpu_ts, &cal).unwrap();
    assert_eq!(
        frame_time,
        47 * MS,
        "idle 6ms bubble must not inflate GPU frame_time"
    );
    assert_eq!(min_delay, 0);
}

#[test]
fn calibration_tracks_clock_drift_smoothly() {
    // 1 tick = 10 ns
    let mut cal = Calibration::new(1_000_000, 100_000_000, 10.0);
    // 1 second later: expected device_ts = 1_000_000 + 100_000_000 = 101_000_000, actual has +400 ticks drift.
    cal.update(101_000_400, 1_100_000_000);
    assert_eq!(cal.base_host_ts, 1_100_000_000);
    assert_eq!(cal.base_device_ts, 101_000_100); // predicted + 400 / 4
    assert_eq!(cal.device_to_host_ns(101_000_200), 1_100_001_000);
}

#[test]
fn translates_vk_submit_info_with_timeline_semaphore_to_submit2() {
    let wait_sems = [11u64];
    let wait_stages = [0x0000_0400u32]; // COLOR_ATTACHMENT_OUTPUT
    let cmds = [22usize, 33usize];
    let sig_sems = [44u64];
    let wait_vals = [7u64];
    let sig_vals = [8u64];
    let timeline = VkTimelineSemaphoreSubmitInfo {
        sType: VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO,
        pNext: null(),
        waitSemaphoreValueCount: 1,
        pWaitSemaphoreValues: wait_vals.as_ptr(),
        signalSemaphoreValueCount: 1,
        pSignalSemaphoreValues: sig_vals.as_ptr(),
    };
    let submit = VkSubmitInfo {
        sType: VK_STRUCTURE_TYPE_SUBMIT_INFO,
        pNext: (&raw const timeline).cast(),
        waitSemaphoreCount: 1,
        pWaitSemaphores: wait_sems.as_ptr(),
        pWaitDstStageMask: wait_stages.as_ptr(),
        commandBufferCount: 2,
        pCommandBuffers: cmds.as_ptr(),
        signalSemaphoreCount: 1,
        pSignalSemaphores: sig_sems.as_ptr(),
    };

    let translated =
        unsafe { translate_submit_info(&[submit]) }.expect("should translate timeline submit");
    assert_eq!(translated.submits.len(), 1);
    let s2 = &translated.submits[0];
    assert_eq!(s2.sType, VK_STRUCTURE_TYPE_SUBMIT_INFO_2);
    assert_eq!(s2.waitSemaphoreInfoCount, 1);
    assert_eq!(s2.commandBufferInfoCount, 2);
    assert_eq!(s2.signalSemaphoreInfoCount, 1);
    unsafe {
        assert_eq!((*s2.pWaitSemaphoreInfos).semaphore, 11);
        assert_eq!((*s2.pWaitSemaphoreInfos).value, 7);
        assert_eq!((*s2.pWaitSemaphoreInfos).stageMask, 0x0000_0400);
        assert_eq!((*s2.pCommandBufferInfos).commandBuffer, 22);
        assert_eq!((*s2.pCommandBufferInfos.add(1)).commandBuffer, 33);
        assert_eq!((*s2.pSignalSemaphoreInfos).semaphore, 44);
        assert_eq!((*s2.pSignalSemaphoreInfos).value, 8);
    }

    // Unknown pNext safely returns None so caller falls back to raw vkQueueSubmit.
    let unknown = BaseInStructure {
        s_type: 999_999,
        p_next: null(),
    };
    let bad = VkSubmitInfo {
        pNext: (&raw const unknown).cast(),
        ..submit
    };
    assert!(unsafe { translate_submit_info(&[bad]) }.is_none());
}

#[test]
#[ignore = "hardware: requires a Vulkan GPU with VK_KHR_calibrated_timestamps and 64-bit graphics timestamps"]
fn real_gpu_pacer_records_and_evaluates_calibrated_timestamps() {
    let ctx = VkContext::global().expect("VkContext::global");
    assert!(
        supported(ctx),
        "expected TitleFramePacer to be supported on {} (calibrated={}, host_query_reset={}, gfx_ts_bits={}, period={})",
        ctx.device_name,
        ctx.extensions.calibrated_timestamps,
        ctx.host_query_reset,
        ctx.graphics_timestamp_valid_bits,
        ctx.timestamp_period_ns,
    );

    let pool_ci = VkCommandPoolCreateInfo {
        sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        pNext: null(),
        flags: 0,
        queueFamilyIndex: ctx.graphics_queue().family(),
    };
    let mut pool = VK_NULL_HANDLE;
    let res = unsafe { (ctx.dev.create_command_pool)(ctx.device, &pool_ci, null(), &mut pool) };
    assert_eq!(res, VK_SUCCESS, "vkCreateCommandPool failed");

    let alloc = VkCommandBufferAllocateInfo {
        sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        pNext: null(),
        commandPool: pool,
        level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
        commandBufferCount: 1,
    };
    let mut cmd: VkCommandBuffer = 0;
    let res = unsafe { (ctx.dev.allocate_command_buffers)(ctx.device, &alloc, &mut cmd) };
    assert_eq!(res, VK_SUCCESS, "vkAllocateCommandBuffers failed");

    let begin = VkCommandBufferBeginInfo {
        sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        pNext: null(),
        flags: VK_COMMAND_BUFFER_USAGE_SIMULTANEOUS_USE_BIT,
        pInheritanceInfo: null(),
    };
    unsafe {
        assert_eq!((ctx.dev.begin_command_buffer)(cmd, &begin), VK_SUCCESS);
        assert_eq!((ctx.dev.end_command_buffer)(cmd), VK_SUCCESS);
    }

    assert!(
        enable(ctx),
        "TitleFramePacer failed to enable on {}",
        ctx.device_name
    );
    assert!(is_active());

    let cmd_info = VkCommandBufferSubmitInfo {
        sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
        pNext: null(),
        commandBuffer: cmd,
        deviceMask: 0,
    };
    let submit = VkSubmitInfo2 {
        sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
        pNext: null(),
        flags: 0,
        waitSemaphoreInfoCount: 0,
        pWaitSemaphoreInfos: null(),
        commandBufferInfoCount: 1,
        pCommandBufferInfos: &cmd_info,
        signalSemaphoreInfoCount: 0,
        pSignalSemaphoreInfos: null(),
    };

    for _ in 0..12 {
        assert!(input(ctx, 0));
        ctx.graphics_queue()
            .submit2(ctx, &[submit], VK_NULL_HANDLE)
            .expect("instrumented graphics_queue.submit2 failed");
        end_frame(ctx);
    }

    // Wait for GPU to finish and run one final evaluation so controller state reflects real GPU timestamps.
    ctx.graphics_queue()
        .wait_idle(ctx)
        .expect("graphics_queue.wait_idle failed");
    assert!(input(ctx, 0));

    let snapshot = {
        let p = pacer(ctx).expect("pacer initialized");
        *p.controller.lock().unwrap_or_else(|e| e.into_inner())
    };
    assert!(
        snapshot.avg_frame_time > 0,
        "expected real GPU timestamp measurement > 0 ns on {}, got {snapshot:?}",
        ctx.device_name
    );

    disable();
    assert!(!is_active());
    let reset_snapshot = {
        let p = pacer(ctx).expect("pacer initialized");
        *p.controller.lock().unwrap_or_else(|e| e.into_inner())
    };
    assert_eq!(
        reset_snapshot.avg_frame_time, 0,
        "disable() must reset controller state"
    );

    unsafe { (ctx.dev.destroy_command_pool)(ctx.device, pool, null()) };
}
