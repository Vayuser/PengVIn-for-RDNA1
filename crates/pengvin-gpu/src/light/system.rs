use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{HDR, OUTPUT, Relaxed};
use crate::d3d12x::{accounts, backend, discard_zero};
use crate::{pacing, pager_vram, streamed, upscaler, vk};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct System {
    pub console: String,
    pub affinity: String,
    pub gpu: String,
    pub driver_id: Option<u32>,
    pub driver_version: Option<u32>,
    pub gpu_percent: Option<u64>,
    pub gpu_mhz: Option<u64>,
    pub gpu_celsius: Option<u64>,
    pub gpu_watts: Option<u64>,
    pub vram_mib: Option<u64>,
    pub vram_free_mib: Option<u64>,
    pub gtt_mib: Option<u64>,
    pub process_vram_mib: Option<u64>,
    pub process_gtt_mib: Option<u64>,
    pub evicted_mib: Option<u64>,
    pub vram_budget_percent: Option<f64>,
    pub rss_mib: Option<u64>,
    pub memory_stall_percent: Option<f64>,
    pub disk_read_bytes: Option<u64>,
    pub cpu_percent: Option<f32>,
    pub busiest_threads: Vec<(String, f32)>,
    pub stream_buffers_mib: Option<u64>,
    pub texture_used_mib: Option<u64>,
    pub texture_fragmented_mib: Option<u64>,
    pub texture_empty_mib: Option<u64>,
    pub pager_mib: u64,
    pub pager_upload_bytes: u64,
    pub pager_cpu_bytes: u64,
    pub pager_budget_skips: u64,
    pub output: [u32; 2],
    pub render: [u32; 2],
    pub hdr: bool,
    pub vsync: bool,
    pub interval_us: u64,
    pub frame_start: String,
    pub upscaler: Option<String>,
    pub frame_generation: Option<String>,
    pub overlay: String,
}

#[derive(Default)]
pub(super) struct Sampler {
    cpu: accounts::CpuSampler,
    driver: Option<u32>,
}

fn number(dir: &Path, file: &str) -> Option<u64> {
    fs::read_to_string(dir.join(file)).ok()?.trim().parse().ok()
}

fn label(runs: upscaler::Runs) -> String {
    format!("{} {}", runs.name, runs.note)
        .trim()
        .chars()
        .take(96)
        .collect()
}

impl Sampler {
    pub(super) fn read(&mut self) -> System {
        let pager = pager_vram::counts();
        let output = OUTPUT.load(Relaxed);
        let ((w, h), _) = discard_zero::sizes();
        use crate::settings::FrameStart;
        let mut sample = System {
            console: crate::console::current().name().to_owned(),
            affinity: format!("{:?}", crate::topology::plan().affinity),
            rss_mib: accounts::process_rss().total.map(accounts::mb),
            disk_read_bytes: fs::read_to_string("/proc/self/io").ok().and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("read_bytes:")?.trim().parse().ok())
            }),
            memory_stall_percent: fs::read_to_string("/proc/pressure/memory").ok().and_then(
                |text| {
                    text.strip_prefix("some avg10=")?
                        .split_whitespace()
                        .next()?
                        .parse()
                        .ok()
                },
            ),
            pager_mib: accounts::mb(pager.slab_bytes),
            pager_upload_bytes: pager.uploaded_bytes,
            pager_cpu_bytes: pager.placed_cpu_bytes,
            pager_budget_skips: pager.budget_skips,
            output: [(output >> 32) as u32, output as u32],
            render: [w, h],
            hdr: HDR.load(Relaxed),
            overlay: format!("{:?}", pengvin_core::hud::level()),
            vsync: vk::swapchain::synced_present(),
            interval_us: pacing::policy().interval() / 1000,
            frame_start: match pacing::frame_start_running() {
                FrameStart::Off => "Off",
                FrameStart::AntiLag => "Anti-Lag 2",
                FrameStart::PresentTimed => "Present-timed",
            }
            .to_owned(),
            upscaler: upscaler::runs().map(label),
            frame_generation: crate::frame_generation_running()
                .then(upscaler::frame_generation)
                .flatten()
                .map(label),
            ..System::default()
        };
        if let Some(cpu) = self.cpu.read() {
            sample.cpu_percent = Some(cpu.process_percent);
            sample.busiest_threads = cpu
                .threads
                .iter()
                .map(|t| (t.class.to_owned(), t.percent))
                .collect();
        }
        if let Some((heap, bytes)) = streamed::footprint() {
            sample.texture_used_mib = Some(accounts::mb(heap.used_bytes + heap.own_bytes));
            sample.texture_empty_mib = Some(accounts::mb(heap.empty_bytes));
            sample.texture_fragmented_mib = Some(accounts::mb(
                heap.block_bytes
                    .saturating_sub(heap.used_bytes + heap.empty_bytes),
            ));
            sample.stream_buffers_mib = Some(accounts::mb(bytes));
        }
        let Some(backend) = backend::initialized() else {
            return sample;
        };
        let ctx = backend.ctx;
        sample.gpu = ctx.device_name.clone();
        sample.driver_id = Some(ctx.driver_id);
        sample.driver_version = Some(*self.driver.get_or_insert_with(|| {
            let mut props = unsafe { std::mem::zeroed() };
            unsafe { (ctx.inst.get_physical_device_properties)(ctx.physical_device, &mut props) };
            props.driverVersion
        }));
        sample.vram_budget_percent = accounts::device_memory_percent();
        let Some(pdev) = ctx.host().pci_pdev.as_deref() else {
            return sample;
        };
        if let Some(device) = accounts::device(pdev) {
            sample.vram_mib = Some(accounts::mb(device.vram_used));
            sample.vram_free_mib = Some(accounts::mb(
                device.vram_total.saturating_sub(device.vram_used),
            ));
            sample.gtt_mib = Some(accounts::mb(device.gtt_used));
        }
        let (process, _, _) = accounts::process_timed();
        if process.clients != 0 {
            sample.process_vram_mib = Some(accounts::mb(process.vram));
            sample.process_gtt_mib = Some(accounts::mb(process.gtt));
            sample.evicted_mib = process.evicted_vram.map(accounts::mb);
        }
        if let Some(dir) = accounts::card_dir(pdev) {
            sample.gpu_percent = number(dir, "gpu_busy_percent");
            if let Some(hw) = fs::read_dir(dir.join("hwmon"))
                .ok()
                .and_then(|mut list| list.next()?.ok())
            {
                let sensor = |name| number(&hw.path(), name);
                sample.gpu_mhz = sensor("freq1_input").map(|hz| hz / 1_000_000);
                sample.gpu_watts = sensor("power1_average")
                    .or_else(|| sensor("power1_input"))
                    .map(|uw| uw / 1_000_000);
                sample.gpu_celsius = sensor("temp1_input").map(|mc| mc / 1000);
            }
        }
        sample
    }
}
