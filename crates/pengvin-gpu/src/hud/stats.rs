//! The figures that are read from the system and from the host's own books a few times a second.

use pengvin_core::hud::Level;

use crate::d3d12x::{accounts, usage};
use crate::um::Origin;
use crate::vk::context::VkContext;

use super::layout::{Stats, Upscaler};

#[derive(Default)]
pub(super) struct Sampler {
    cpu: accounts::CpuSampler,
    last_upscale: Option<u64>,
    last_generate: Option<u64>,
}

impl Sampler {
    pub(super) fn gather(
        &mut self,
        ctx: &VkContext,
        output: (u32, u32),
        title: (u32, u32),
        hdr: bool,
        level: Level,
    ) -> Stats {
        if level == Level::Mini {
            // Its line is the frame times alone: nothing is read.
            *self = Self::default();
            return Stats::default();
        }
        let mut stats = Stats {
            output,
            title: if title == output { (0, 0) } else { title },
            hdr,
            // "AMD Radeon RX 9070 XT (RADV GFX1201)": the driver's part does not fit the panel.
            adapter: ctx
                .device_name
                .split(" (")
                .next()
                .unwrap_or_default()
                .to_string(),
            ..Stats::default()
        };
        if level == Level::Ultra {
            stats.allocated = usage::by_use();
            stats.cpu = self.cpu.read();
            let appearance = super::appearance();
            stats.upscaler_configured = appearance.upscaler;
            let upscale = crate::external::upscaler_dispatches();
            stats.upscaler_active = self
                .last_upscale
                .replace(upscale)
                .map(|previous| upscale > previous);
            let framegen = crate::upscaler::generation_state();
            stats.framegen_configured = framegen.0 != crate::vk::framegen::FrameGen::Off;
            stats.framegen_active = self
                .last_generate
                .replace(framegen.1)
                .map(|previous| framegen.1 > previous);
            stats.framegen = Some(framegen);
        } else {
            *self = Self::default();
        }
        stats.upscaler = crate::upscaler::runs().map(|runs| {
            let (render, upscaled) = crate::d3d12x::discard_zero::sizes();
            Upscaler {
                name: runs.name,
                note: runs.note,
                render: if upscaled.0 > 0 { render } else { (0, 0) },
                output: upscaled,
            }
        });
        stats.frame_generation = crate::upscaler::frame_generation().map(|runs| (runs.name, runs.note));
        stats.ram_used = accounts::process_rss().total.unwrap_or(0);
        if level == Level::Full {
            let by_origin = crate::um::accounts();
            let card = |origin: Origin| {
                crate::um::ORIGINS
                    .iter()
                    .position(|&o| o == origin)
                    .map_or(0, |i| by_origin[i].card)
            };
            stats.vram_parts = [
                card(Origin::Images),
                card(Origin::TitleCommitted)
                    + card(Origin::TitlePages)
                    + card(Origin::TitleResources),
                card(Origin::Ours),
            ];
        }
        let Some(pdev) = ctx.host().pci_pdev.as_deref() else {
            return stats;
        };
        if let Some(device) = accounts::device(pdev) {
            (stats.vram_used, stats.vram_total) = (device.vram_used, device.vram_total);
        }
        stats.evicted =
            accounts::refresh_budget_sample(std::time::Duration::from_millis(250)).evicted_vram;
        if let Some(dir) = accounts::card_dir(pdev) {
            let read = |path: std::path::PathBuf| std::fs::read_to_string(path).ok();
            stats.card_busy_percent =
                read(dir.join("gpu_busy_percent")).and_then(|s| s.trim().parse().ok());
            let hwmon = std::fs::read_dir(dir.join("hwmon"))
                .ok()
                .and_then(|mut d| d.next()?.ok())
                .map(|e| e.path());
            if let Some(hwmon) = hwmon {
                let number =
                    |name: &str| read(hwmon.join(name)).and_then(|s| s.trim().parse::<u64>().ok());
                // Microwatts and hertz.
                stats.card_power_w = number("power1_average")
                    .or_else(|| number("power1_input"))
                    .map(|uw| uw as f32 / 1e6);
                stats.card_mhz = number("freq1_input").map(|hz| (hz / 1_000_000) as u32);
            }
        }
        stats
    }
}
