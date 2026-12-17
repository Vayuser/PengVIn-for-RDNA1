use super::*;
mod bridge;
mod compute;
mod programs;
pub use bridge::factory_address;
pub use programs::{ARCHIVE, ARCHIVE_SHA, DLL, DLL_SHA, extract, install, verify_dll};

#[derive(Debug, Clone)]
pub struct Asked {
    pub folder: PathBuf,
    pub enabled: bool,
}

static FAILED: AtomicBool = AtomicBool::new(false);

pub fn available() -> bool {
    programs::library().is_some() && !FAILED.load(Ordering::Acquire)
}

pub(super) fn failed(why: &str) {
    if !FAILED.swap(true, Ordering::AcqRel) {
        release_inputs();
        tracing::error!(why, "XeFG disabled; presenting rendered frames")
    }
}

pub(super) struct Engine {
    model: bridge::Model,
    compute: compute::Compute,
    color: OwnImage,
    previous: Option<(Arc<Inputs>, Prepare)>,
    held: Vec<Option<Arc<Inputs>>>,
    render: [u32; 2],
    flags: u32,
}

fn flags(upscaler: u32) -> u32 {
    u32::from(upscaler & FFX_DEPTH_INVERTED != 0)
        | (u32::from(upscaler & FFX_MOTION_VECTORS_JITTER_CANCELLATION != 0) << 4)
}

impl Engine {
    pub(super) fn new(
        ctx: &'static VkContext,
        size: [u32; 2],
        format: VkFormat,
        render: [u32; 2],
        upscaler: u32,
        slots: usize,
    ) -> Result<Self, String> {
        let hdr = format == VK_FORMAT_A2B10G10R10_UNORM_PACK32;
        let flags = flags(upscaler);
        let pci = ctx
            .extensions
            .xefg
            .ok_or("XeFG unavailable on this Vulkan device")?;
        let color = OwnImage::new(
            ctx,
            size,
            format,
            VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
            VK_IMAGE_ASPECT_COLOR_BIT,
            "XeFG history",
        )?;
        let model = bridge::Model::new(pci, size, render, if hdr { 24 } else { 28 }, flags)?;
        Ok(Self {
            model,
            compute: compute::Compute::new(ctx, hdr),
            color,
            previous: None,
            held: vec![None; slots],
            render,
            flags,
        })
    }
    pub(super) fn fits(&self, render: [u32; 2], upscaler: u32) -> bool {
        self.render == render && self.flags == flags(upscaler)
    }
    pub(super) fn generate(
        &mut self,
        cmd: VkCommandBuffer,
        g: &Generation,
        back: &OwnImage,
        out: &OwnImage,
    ) -> Result<(), String> {
        let (prev, v) = self.previous.as_ref().ok_or("XeFG has no previous frame")?;
        let (ops, tensors) = self.model.run(v, &g.values)?;
        self.compute.record(
            cmd,
            [
                0,
                self.color.view,
                prev.depth.view,
                prev.motion.view,
                back.view,
                g.inputs.depth.view,
                g.inputs.motion.view,
                out.view,
            ],
            &ops,
            tensors,
        )?;
        self.model.recycle(ops);
        Ok(())
    }
    pub(super) fn remember(&mut self, slot: usize, g: &Generation, back: &mut OwnImage) {
        std::mem::swap(back, &mut self.color);
        self.held[slot] = self
            .previous
            .replace((Arc::clone(&g.inputs), g.values))
            .map(|(i, _)| i);
    }
}
