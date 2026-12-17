use super::*;

const SAMPLED: (VkImageLayout, VkFlags64, VkFlags64) = (
    VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
    VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
    VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
);
const DRAWN: (VkImageLayout, VkFlags64, VkFlags64) = (
    VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
    VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
    VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
);
const DISCARD: (VkImageLayout, VkFlags64, VkFlags64) = (
    VK_IMAGE_LAYOUT_UNDEFINED,
    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
    VK_ACCESS_2_NONE,
);
const WRITTEN: VkMemoryBarrier2 = VkMemoryBarrier2 {
    sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
    pNext: std::ptr::null(),
    srcStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
    srcAccessMask: VK_ACCESS_2_MEMORY_WRITE_BIT,
    dstStageMask: VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
    dstAccessMask: VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
};

pub(crate) struct Over<'a> {
    planes: Vec<(Plane<'a>, Placed)>,
    cached: Option<Cached>,
}

struct Cached {
    image: VkImage,
    view: VkImageView,
    copy: Option<(VkImage, VkImageView)>,
}

impl Composer {
    pub(crate) fn split<'a>(
        &self,
        planes: &[Plane<'a>],
        extent: VkExtent2D,
        sdr_output: bool,
    ) -> Option<Over<'a>> {
        let (scene, ui) = planes.split_first()?;
        let expected = match self.output {
            Output::Sdr
                if sdr_output
                    && matches!(
                        self.format,
                        VK_FORMAT_B8G8R8A8_UNORM | VK_FORMAT_R8G8B8A8_UNORM
                    ) =>
            {
                Space::Srgb
            }
            Output::Hdr10 if !sdr_output => Space::Pq,
            _ => return None,
        };
        if scene.space != expected
            || scene.key.is_some()
            || ui.iter().any(|p| p.space != Space::Srgb || p.key.is_some())
        {
            return None;
        }
        let shapes: Vec<_> = planes.iter().map(Plane::shape).collect();
        let mut placed = place(&shapes, extent).into_iter();
        placed.next()??;
        let planes = ui
            .iter()
            .zip(placed)
            .filter_map(|(plane, p)| Some((*plane, p?)))
            .collect();
        Some(Over {
            planes,
            cached: None,
        })
    }

    pub(crate) fn cache_layer(&self, over: &mut Over, extent: VkExtent2D, amd: bool) -> Option<()> {
        let (image, view, copy) = match self.output {
            Output::Sdr if amd => return Some(()),
            Output::Sdr => {
                let (image, view, _) = self.intermediate(&self.staging, extent, self.format)?;
                (image, view, None)
            }
            Output::Hdr10 => {
                let (image, view, _) = self.grid(extent)?;
                let copy = if amd {
                    let (source, view, _) =
                        self.intermediate(&self.staging, extent, self.format)?;
                    Some((source, view))
                } else {
                    None
                };
                (image, view, copy)
            }
        };
        over.cached = Some(Cached { image, view, copy });
        Some(())
    }

    pub(crate) fn record_scene(
        &self,
        cmd: VkCommandBuffer,
        planes: &[Plane],
        target: VkImage,
        view: VkImageView,
        extent: VkExtent2D,
        final_layout: VkImageLayout,
    ) {
        let scene = &planes[..1];
        let hdr = (self.output == Output::Hdr10).then(|| {
            if scene[0].shape().covers(extent) {
                Hdr::Unchanged
            } else {
                Hdr::Grid(
                    self.grid(extent)
                        .expect("the layer already holds the HDR grid"),
                )
            }
        });
        self.record_into(
            cmd,
            scene,
            target,
            view,
            extent,
            final_layout,
            Composition::Scene,
            hdr,
            None,
            false,
        );
    }

    pub(crate) fn record_layer(
        &self,
        cmd: VkCommandBuffer,
        extent: VkExtent2D,
        over: &Over,
        hud: Option<PerfHud>,
    ) -> Option<u64> {
        let layer = over.cached.as_ref()?;
        let onto = usize::from(self.output == Output::Hdr10);
        self.barrier(
            cmd,
            Some(&WRITTEN),
            &[transition(layer.image, DISCARD, DRAWN)],
        );
        self.begin_clearing(cmd, layer.view, extent, VK_ATTACHMENT_LOAD_OP_CLEAR, 0.0);
        for (plane, placed) in &over.planes {
            self.draw_plane(cmd, onto, true, plane, placed);
        }
        let cost = hud.map(|hud| self.draw_perf_hud(cmd, onto, extent, hud));
        unsafe { (self.ctx.dev.cmd_end_rendering)(cmd) };
        self.barrier(cmd, None, &[transition(layer.image, DRAWN, SAMPLED)]);
        cost
    }

    pub(crate) fn record_shown(
        &self,
        cmd: VkCommandBuffer,
        frame: (VkImage, VkImageLayout),
        output: (VkImage, VkImageView, VkImageLayout),
        extent: VkExtent2D,
        over: &Over,
    ) {
        if let Some((source, view)) = over.cached.as_ref().and_then(|layer| layer.copy) {
            copy_shown(self.ctx, cmd, frame, (source, SAMPLED), extent);
            self.combine_layer(cmd, (view, SAMPLED.0), output, extent, over);
            return;
        }
        let (image, view, layout) = output;
        copy_shown(self.ctx, cmd, frame, (image, DRAWN), extent);
        self.barrier(cmd, Some(&WRITTEN), &[]);
        self.begin(cmd, view, extent, VK_ATTACHMENT_LOAD_OP_LOAD);
        for (plane, placed) in &over.planes {
            self.draw_plane(cmd, 0, true, plane, placed);
        }
        self.finish_frame(cmd, image, layout, extent);
    }

    pub(crate) fn combine_layer(
        &self,
        cmd: VkCommandBuffer,
        source: (VkImageView, VkImageLayout),
        output: (VkImage, VkImageView, VkImageLayout),
        extent: VkExtent2D,
        over: &Over,
    ) {
        let layer = over.cached.as_ref().expect("prepared frame overlay");
        let (image, view, layout) = output;
        self.barrier(cmd, None, &[transition(image, DISCARD, DRAWN)]);
        self.begin(cmd, view, extent, VK_ATTACHMENT_LOAD_OP_DONT_CARE);
        let whole = Placed {
            viewport: VkViewport {
                x: 0.0,
                y: 0.0,
                width: extent.width as f32,
                height: extent.height as f32,
                minDepth: 0.0,
                maxDepth: 1.0,
            },
            uv: [0.0, 0.0, 1.0, 1.0],
            footprint: [1.0, 1.0],
        };
        self.bind_texture(cmd, 1, layer.view, SAMPLED.0);
        self.draw(
            cmd,
            self.combine,
            source.0,
            source.1,
            (extent.width, extent.height),
            &whole,
            None,
        );
        self.finish_frame(cmd, image, layout, extent);
    }

    fn finish_frame(
        &self,
        cmd: VkCommandBuffer,
        image: VkImage,
        layout: VkImageLayout,
        extent: VkExtent2D,
    ) {
        crate::menu_overlay::draw(self.ctx, cmd, extent);
        unsafe { (self.ctx.dev.cmd_end_rendering)(cmd) };
        let shown = transition(
            image,
            DRAWN,
            (
                layout,
                VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                VK_ACCESS_2_MEMORY_READ_BIT,
            ),
        );
        self.barrier(cmd, None, &[shown]);
    }
}
