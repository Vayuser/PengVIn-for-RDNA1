//! Every image stays in `GENERAL`: barriers become Synchronization2 memory dependencies.

use crate::d3d12x::backend::{
    self, QueueKind, VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT, VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
    VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT, VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT,
    VK_ACCESS_2_INDEX_READ_BIT, VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT, VK_ACCESS_2_MEMORY_READ_BIT,
    VK_ACCESS_2_MEMORY_WRITE_BIT, VK_ACCESS_2_NONE, VK_ACCESS_2_SHADER_READ_BIT,
    VK_ACCESS_2_SHADER_SAMPLED_READ_BIT, VK_ACCESS_2_SHADER_STORAGE_READ_BIT,
    VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT, VK_ACCESS_2_SHADER_WRITE_BIT,
    VK_ACCESS_2_TRANSFER_READ_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT, VK_ACCESS_2_UNIFORM_READ_BIT,
    VK_ACCESS_2_VERTEX_ATTRIBUTE_READ_BIT, VK_IMAGE_ASPECT_COLOR_BIT,
    VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
    VK_IMAGE_LAYOUT_DEPTH_STENCIL_READ_ONLY_OPTIMAL, VK_IMAGE_LAYOUT_GENERAL,
    VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_UNDEFINED, VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR,
    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT,
    VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT, VK_PIPELINE_STAGE_2_CLEAR_BIT,
    VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT, VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
    VK_PIPELINE_STAGE_2_CONDITIONAL_RENDERING_BIT_EXT, VK_PIPELINE_STAGE_2_COPY_BIT,
    VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT, VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT,
    VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT, VK_PIPELINE_STAGE_2_INDEX_INPUT_BIT,
    VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT, VK_PIPELINE_STAGE_2_NONE,
    VK_PIPELINE_STAGE_2_RESOLVE_BIT, VK_PIPELINE_STAGE_2_VERTEX_ATTRIBUTE_INPUT_BIT,
    VK_QUEUE_FAMILY_IGNORED, VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
    VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2, VK_STRUCTURE_TYPE_MEMORY_BARRIER_2, VkAccessFlags2,
    VkClearColorValue, VkCommandBuffer, VkDependencyInfo, VkImageLayout, VkImageMemoryBarrier2,
    VkImageSubresourceRange, VkMemoryBarrier2, VkPipelineStageFlags2,
};
use crate::object::This;
use crate::settings::DiscardZero;
use crate::vk::ffi::{
    VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR,
    VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR,
};

pub(crate) const STATE_COMMON: u32 = 0;
pub(crate) const STATE_VERTEX_AND_CBV: u32 = 0x1;
pub(crate) const STATE_INDEX_BUFFER: u32 = 0x2;
pub(crate) const STATE_RENDER_TARGET: u32 = 0x4;
pub(crate) const STATE_UNORDERED_ACCESS: u32 = 0x8;
pub(crate) const STATE_DEPTH_WRITE: u32 = 0x10;
pub(crate) const STATE_DEPTH_READ: u32 = 0x20;
pub(crate) const STATE_NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
pub(crate) const STATE_PIXEL_SHADER_RESOURCE: u32 = 0x80;
pub(crate) const STATE_STREAM_OUT: u32 = 0x100;
pub(crate) const STATE_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const STATE_COPY_DEST: u32 = 0x400;
pub(crate) const STATE_COPY_SOURCE: u32 = 0x800;
pub(crate) const STATE_RESOLVE_DEST: u32 = 0x1000;
pub(crate) const STATE_RESOLVE_SOURCE: u32 = 0x2000;
pub(crate) const STATE_RT_ACCELERATION_STRUCTURE: u32 = 0x40_0000;

pub(crate) fn state_to_vk(state: u32) -> (VkPipelineStageFlags2, VkAccessFlags2, VkImageLayout) {
    state_to_vk_for(state, crate::host_rt::active())
}

fn state_to_vk_for(
    state: u32,
    host_rt: bool,
) -> (VkPipelineStageFlags2, VkAccessFlags2, VkImageLayout) {
    if state == STATE_COMMON {
        return (
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
            VK_IMAGE_LAYOUT_GENERAL,
        );
    }

    let mut stage = VK_PIPELINE_STAGE_2_NONE;
    let mut access = VK_ACCESS_2_NONE;

    if state & STATE_VERTEX_AND_CBV != 0 {
        stage |= VK_PIPELINE_STAGE_2_VERTEX_ATTRIBUTE_INPUT_BIT | VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT;
        access |= VK_ACCESS_2_VERTEX_ATTRIBUTE_READ_BIT | VK_ACCESS_2_UNIFORM_READ_BIT;
    }
    if state & STATE_INDEX_BUFFER != 0 {
        stage |= VK_PIPELINE_STAGE_2_INDEX_INPUT_BIT;
        access |= VK_ACCESS_2_INDEX_READ_BIT;
    }
    if state & STATE_RENDER_TARGET != 0 {
        stage |= VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT;
        access |= VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT;
    }
    if state & STATE_UNORDERED_ACCESS != 0 {
        stage |= VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT;
        access |= VK_ACCESS_2_SHADER_STORAGE_READ_BIT | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT;
    }
    if state & STATE_DEPTH_WRITE != 0 {
        stage |= VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
            | VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT;
        access |= VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT
            | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT;
    }
    if state & STATE_DEPTH_READ != 0 {
        stage |= VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
            | VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT;
        access |= VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT;
    }
    if state & STATE_NON_PIXEL_SHADER_RESOURCE != 0 {
        stage |= VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT;
        access |= VK_ACCESS_2_SHADER_SAMPLED_READ_BIT | VK_ACCESS_2_SHADER_READ_BIT;
        if host_rt {
            stage |= VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR;
        }
    }
    if state & STATE_PIXEL_SHADER_RESOURCE != 0 {
        stage |= VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT;
        access |= VK_ACCESS_2_SHADER_SAMPLED_READ_BIT | VK_ACCESS_2_SHADER_READ_BIT;
    }
    if state & STATE_INDIRECT_ARGUMENT != 0 {
        stage |= VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT;
        access |= VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT;
    }
    if state & STATE_COPY_DEST != 0 {
        stage |= VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT;
        access |= VK_ACCESS_2_TRANSFER_WRITE_BIT;
    }
    if state & STATE_COPY_SOURCE != 0 {
        stage |= VK_PIPELINE_STAGE_2_COPY_BIT;
        access |= VK_ACCESS_2_TRANSFER_READ_BIT;
    }
    if state & STATE_RESOLVE_DEST != 0 {
        stage |= VK_PIPELINE_STAGE_2_RESOLVE_BIT;
        access |= VK_ACCESS_2_TRANSFER_WRITE_BIT;
    }
    if state & STATE_RESOLVE_SOURCE != 0 {
        stage |= VK_PIPELINE_STAGE_2_RESOLVE_BIT;
        access |= VK_ACCESS_2_TRANSFER_READ_BIT;
    }
    if state & STATE_RT_ACCELERATION_STRUCTURE != 0 {
        stage |= VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT;
        access |= VK_ACCESS_2_SHADER_READ_BIT | VK_ACCESS_2_SHADER_WRITE_BIT;
        if host_rt {
            stage |= VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR;
            access |= VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR
                | VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR;
        }
    }
    if state & STATE_STREAM_OUT != 0 {
        stage |= VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT;
        access |= VK_ACCESS_2_MEMORY_WRITE_BIT;
    }

    if stage == VK_PIPELINE_STAGE_2_NONE {
        stage = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT;
    }

    let layout = if state & STATE_RENDER_TARGET != 0 {
        VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL
    } else if state & STATE_DEPTH_WRITE != 0 {
        VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL
    } else if state & STATE_UNORDERED_ACCESS != 0 {
        VK_IMAGE_LAYOUT_GENERAL
    } else if state & (STATE_COPY_DEST | STATE_RESOLVE_DEST) != 0 {
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL
    } else if state & (STATE_COPY_SOURCE | STATE_RESOLVE_SOURCE) != 0 {
        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL
    } else if state & STATE_DEPTH_READ != 0 {
        VK_IMAGE_LAYOUT_DEPTH_STENCIL_READ_ONLY_OPTIMAL
    } else if state & (STATE_PIXEL_SHADER_RESOURCE | STATE_NON_PIXEL_SHADER_RESOURCE) != 0 {
        VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL
    } else {
        VK_IMAGE_LAYOUT_GENERAL
    };

    (stage, access, layout)
}

pub(crate) fn emit(cmd: VkCommandBuffer, src_stage: VkPipelineStageFlags2, src_access: VkAccessFlags2, dst_stage: VkPipelineStageFlags2, dst_access: VkAccessFlags2) {
    let mem = VkMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: src_stage,
        src_access_mask: src_access,
        dst_stage_mask: dst_stage,
        dst_access_mask: dst_access,
    };
    emit_dependency(cmd, Some(mem), &[]);
}

pub(crate) fn emit_images(cmd: VkCommandBuffer, images: &[VkImageMemoryBarrier2]) {
    emit_dependency(cmd, None, images);
}

pub(crate) fn image_barrier(
    src_stage: VkPipelineStageFlags2,
    src_access: VkAccessFlags2,
    dst_stage: VkPipelineStageFlags2,
    dst_access: VkAccessFlags2,
    image: u64,
    subresource_range: VkImageSubresourceRange,
) -> VkImageMemoryBarrier2 {
    VkImageMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: src_stage,
        src_access_mask: src_access,
        dst_stage_mask: dst_stage,
        dst_access_mask: dst_access,
        old_layout: VK_IMAGE_LAYOUT_GENERAL,
        new_layout: VK_IMAGE_LAYOUT_GENERAL,
        src_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
        dst_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
        image,
        subresource_range,
    }
}

fn emit_dependency(
    cmd: VkCommandBuffer,
    mem: Option<VkMemoryBarrier2>,
    images: &[VkImageMemoryBarrier2],
) {
    if cmd == 0 || (mem.is_none() && images.is_empty()) {
        return;
    }
    let Some(vk) = backend::get() else {
        return;
    };
    let mem_arr;
    let (memory_barrier_count, p_memory_barriers) = match mem {
        Some(m) => {
            mem_arr = [m];
            (1u32, mem_arr.as_ptr())
        }
        None => (0u32, std::ptr::null()),
    };
    let dep = VkDependencyInfo {
        s_type: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        p_next: std::ptr::null(),
        dependency_flags: 0,
        memory_barrier_count,
        p_memory_barriers,
        buffer_memory_barrier_count: 0,
        p_buffer_memory_barriers: std::ptr::null(),
        image_memory_barrier_count: images.len() as u32,
        p_image_memory_barriers: if images.is_empty() { std::ptr::null() } else { images.as_ptr() },
    };
    unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
}

/// Stage groups with work recorded since the last flushing barrier; starts `ALL` per command buffer since earlier work on the queue may be in flight.
/// `SHADER_WRITE` clears only via a global `VkMemoryBarrier2` carrying a shader write access (RADV `l2_wb_pending`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirtyStages(u8);

impl DirtyStages {
    const GFX_EXEC: u8 = 1 << 0;
    const CS_EXEC: u8 = 1 << 1;
    const SHADER_WRITE: u8 = 1 << 2;

    pub(crate) const GFX_SHADERS: u8 = Self::GFX_EXEC | Self::SHADER_WRITE;
    pub(crate) const COMPUTE: u8 = Self::CS_EXEC | Self::SHADER_WRITE;
    pub(crate) const COLOR_ATT: u8 = 1 << 3;
    pub(crate) const DEPTH_ATT: u8 = 1 << 4;
    pub(crate) const TRANSFER: u8 = 1 << 5;

    pub(crate) const NONE: Self = Self(0);
    pub(crate) const ALL: Self =
        Self(Self::GFX_SHADERS | Self::COMPUTE | Self::COLOR_ATT | Self::DEPTH_ATT | Self::TRANSFER);

    const SHADER_WRITE_ACCESS: VkAccessFlags2 = VK_ACCESS_2_SHADER_WRITE_BIT
        | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT
        | VK_ACCESS_2_MEMORY_WRITE_BIT;

    #[inline]
    pub(crate) fn mark(&mut self, bits: u8) {
        self.0 |= bits;
    }

    #[inline]
    pub(crate) fn mark_all(&mut self) {
        *self = Self::ALL;
    }

    #[inline]
    pub(crate) fn clear_all(&mut self) {
        *self = Self::NONE;
    }

    pub(crate) fn prune(
        self,
        src_stage: VkPipelineStageFlags2,
        src_access: VkAccessFlags2,
        dst_stage: VkPipelineStageFlags2,
        dst_access: VkAccessFlags2,
    ) -> Option<(
        VkPipelineStageFlags2,
        VkAccessFlags2,
        VkPipelineStageFlags2,
        VkAccessFlags2,
    )> {
        self.prune_inner(src_stage, src_access, dst_stage, dst_access, true)
    }

    /// Per-image barriers do not set RADV's `l2_wb_pending`, so shader stages are pruned by `GFX_EXEC`/`CS_EXEC` only.
    pub(crate) fn prune_image(
        self,
        src_stage: VkPipelineStageFlags2,
        src_access: VkAccessFlags2,
        dst_stage: VkPipelineStageFlags2,
        dst_access: VkAccessFlags2,
    ) -> Option<(
        VkPipelineStageFlags2,
        VkAccessFlags2,
        VkPipelineStageFlags2,
        VkAccessFlags2,
    )> {
        self.prune_inner(src_stage, src_access, dst_stage, dst_access, false)
    }

    fn prune_inner(
        self,
        src_stage: VkPipelineStageFlags2,
        src_access: VkAccessFlags2,
        dst_stage: VkPipelineStageFlags2,
        dst_access: VkAccessFlags2,
        for_global_mem: bool,
    ) -> Option<(
        VkPipelineStageFlags2,
        VkAccessFlags2,
        VkPipelineStageFlags2,
        VkAccessFlags2,
    )> {
        if src_stage & VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT != 0 {
            return Some((src_stage, src_access, dst_stage, dst_access));
        }

        let (mut ss, mut sa) = (src_stage, src_access);
        let need_l2_wb_mark =
            for_global_mem && self.0 & Self::SHADER_WRITE != 0 && sa & Self::SHADER_WRITE_ACCESS != 0;
        let has_cs_stage = ss & VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT != 0;
        let cs_exec = self.0 & Self::CS_EXEC != 0;
        let gfx_exec = self.0 & Self::GFX_EXEC != 0;

        // If a global `VkMemoryBarrier2` is still needed to arm RADV's `l2_wb_pending`, keep COMPUTE_SHADER_BIT rather than re-emit PS_PARTIAL_FLUSH.
        let cs_needed = cs_exec || (need_l2_wb_mark && !gfx_exec && has_cs_stage);
        let gfx_needed = gfx_exec || (need_l2_wb_mark && !cs_needed);

        if !gfx_needed {
            ss &= !(PRE_RASTERIZATION
                | VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT
                | VK_PIPELINE_STAGE_2_VERTEX_ATTRIBUTE_INPUT_BIT
                | VK_PIPELINE_STAGE_2_INDEX_INPUT_BIT);
            if ss & VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT != 0 {
                ss &= !VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT;
                if self.0 & Self::COLOR_ATT != 0 {
                    ss |= VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT;
                }
                if self.0 & Self::DEPTH_ATT != 0 {
                    ss |= VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
                        | VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT;
                }
            }
        }
        if !cs_needed {
            ss &= !VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT;
        }
        if !gfx_needed && !cs_needed {
            ss &= !VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT;
            sa &= !(VK_ACCESS_2_SHADER_READ_BIT
                | VK_ACCESS_2_SHADER_WRITE_BIT
                | VK_ACCESS_2_SHADER_SAMPLED_READ_BIT
                | VK_ACCESS_2_SHADER_STORAGE_READ_BIT
                | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT
                | VK_ACCESS_2_UNIFORM_READ_BIT
                | VK_ACCESS_2_VERTEX_ATTRIBUTE_READ_BIT
                | VK_ACCESS_2_INDEX_READ_BIT
                | VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT);
        }
        if self.0 & Self::COLOR_ATT == 0 {
            ss &= !VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT;
            sa &= !(VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT);
        }
        if self.0 & Self::DEPTH_ATT == 0 {
            ss &= !(VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
                | VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT);
            sa &= !(VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT
                | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT);
        }
        if self.0 & Self::TRANSFER == 0 {
            ss &= !(VK_PIPELINE_STAGE_2_COPY_BIT
                | VK_PIPELINE_STAGE_2_CLEAR_BIT
                | VK_PIPELINE_STAGE_2_RESOLVE_BIT
                | VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT);
            sa &= !(VK_ACCESS_2_TRANSFER_READ_BIT | VK_ACCESS_2_TRANSFER_WRITE_BIT);
        }

        if ss == VK_PIPELINE_STAGE_2_NONE {
            sa = VK_ACCESS_2_NONE;
            if dst_access == VK_ACCESS_2_NONE && dst_stage & PFP_DST_STAGES == 0 {
                return None;
            }
        }

        Some((ss, sa, dst_stage, dst_access))
    }

    pub(crate) fn update_after_emit(
        &mut self,
        src_stage: VkPipelineStageFlags2,
        src_access: VkAccessFlags2,
    ) {
        let flushes_shader_writes = src_access & Self::SHADER_WRITE_ACCESS != 0;
        if src_stage & VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT != 0 {
            self.0 &= !(Self::GFX_EXEC | Self::CS_EXEC);
            if flushes_shader_writes {
                self.0 &= !Self::SHADER_WRITE;
            }
            if src_access & (VK_ACCESS_2_MEMORY_WRITE_BIT | VK_ACCESS_2_TRANSFER_WRITE_BIT) != 0 {
                self.0 &= !Self::TRANSFER;
            }
            if src_access & (VK_ACCESS_2_MEMORY_WRITE_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT) != 0 {
                self.0 &= !Self::COLOR_ATT;
            }
            if src_access & (VK_ACCESS_2_MEMORY_WRITE_BIT | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT) != 0 {
                self.0 &= !Self::DEPTH_ATT;
            }
            return;
        }
        let gfx_drained = (src_stage & VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT != 0)
            || (src_stage & PRE_RASTERIZATION != 0
                && src_stage & VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT != 0);
        let cs_drained = src_stage & VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT != 0;
        if gfx_drained {
            self.0 &= !Self::GFX_EXEC;
        }
        if cs_drained {
            self.0 &= !Self::CS_EXEC;
        }
        // RADV's `l2_wb_pending` is command-buffer-wide: once every writing shader stage retired, a global barrier with a shader write access covers all prior shader writes.
        if flushes_shader_writes
            && (gfx_drained || cs_drained)
            && self.0 & (Self::GFX_EXEC | Self::CS_EXEC) == 0
        {
            self.0 &= !Self::SHADER_WRITE;
        }
        if src_stage
            & (VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT | VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT)
            != 0
            && src_access & VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT != 0
        {
            self.0 &= !Self::COLOR_ATT;
        }
        if src_stage
            & (VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT | VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT)
            != 0
            && src_access & VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT != 0
        {
            self.0 &= !Self::DEPTH_ATT;
        }
        if (src_stage & VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT == VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT
            || (src_stage & VK_PIPELINE_STAGE_2_COPY_BIT != 0
                && src_stage & VK_PIPELINE_STAGE_2_CLEAR_BIT != 0))
            && src_access & (VK_ACCESS_2_TRANSFER_WRITE_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT) != 0
        {
            self.0 &= !Self::TRANSFER;
        }
    }

    /// Per-image barriers do not set `l2_wb_pending` or flush other non-coherent images, so write bits stay dirty until a global barrier.
    pub(crate) fn update_after_image_emit(&mut self, src_stage: VkPipelineStageFlags2) {
        if src_stage & VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT != 0 {
            self.0 &= !(Self::GFX_EXEC | Self::CS_EXEC);
            return;
        }
        let gfx_drained = (src_stage & VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT != 0)
            || (src_stage & PRE_RASTERIZATION != 0
                && src_stage & VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT != 0);
        if gfx_drained {
            self.0 &= !Self::GFX_EXEC;
        }
        if src_stage & VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT != 0 {
            self.0 &= !Self::CS_EXEC;
        }
    }

    pub(crate) fn prune_and_update(
        &mut self,
        src_stage: VkPipelineStageFlags2,
        src_access: VkAccessFlags2,
        dst_stage: VkPipelineStageFlags2,
        dst_access: VkAccessFlags2,
    ) -> Option<(
        VkPipelineStageFlags2,
        VkAccessFlags2,
        VkPipelineStageFlags2,
        VkAccessFlags2,
    )> {
        let (ss, sa, ds, da) = self.prune(src_stage, src_access, dst_stage, dst_access)?;
        self.update_after_emit(ss, sa);
        Some((ss, sa, ds, da))
    }
}

const WORK_STAGES: VkPipelineStageFlags2 =
    VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT;

const WORK_WRITES: VkAccessFlags2 = VK_ACCESS_2_SHADER_WRITE_BIT
    | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT
    | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT
    | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT
    | VK_ACCESS_2_TRANSFER_WRITE_BIT;

pub(crate) fn before_records(cmd: VkCommandBuffer, dirty: &mut DirtyStages) {
    let (dst_stage, dst_access) = (VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT, VK_ACCESS_2_SHADER_STORAGE_READ_BIT);
    if *dirty == DirtyStages::ALL {
        emit(cmd, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_MEMORY_WRITE_BIT, dst_stage, dst_access);
        dirty.update_after_emit(VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_MEMORY_WRITE_BIT);
        return;
    }
    if let Some((ss, sa, ds, da)) = dirty.prune_and_update(WORK_STAGES, WORK_WRITES, dst_stage, dst_access) {
        emit(cmd, ss, sa, ds, da);
    }
}

pub(crate) fn full_barrier(cmd: VkCommandBuffer) {
    emit(
        cmd,
        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        VK_ACCESS_2_MEMORY_WRITE_BIT,
        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
    );
}

pub(crate) fn uav_pre_clear_masks(
    queue: QueueKind,
) -> (
    VkPipelineStageFlags2,
    VkAccessFlags2,
    VkPipelineStageFlags2,
    VkAccessFlags2,
) {
    let (src_stage, src_access) = mask_for_queue(
        queue,
        VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT
            | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT
            | VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
        VK_ACCESS_2_SHADER_STORAGE_READ_BIT
            | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT
            | VK_ACCESS_2_SHADER_READ_BIT
            | VK_ACCESS_2_TRANSFER_READ_BIT
            | VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_ACCESS_2_MEMORY_WRITE_BIT,
    );
    let (dst_stage, dst_access) = mask_for_queue(
        queue,
        VK_PIPELINE_STAGE_2_CLEAR_BIT | VK_PIPELINE_STAGE_2_COPY_BIT,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
    );
    (src_stage, src_access, dst_stage, dst_access)
}

pub(crate) fn uav_pre_clear_barrier(
    cmd: VkCommandBuffer,
    queue: QueueKind,
    dirty: &mut DirtyStages,
) {
    let (src_stage, src_access, dst_stage, dst_access) = uav_pre_clear_masks(queue);
    if let Some((ss, sa, ds, da)) = dirty.prune_and_update(src_stage, src_access, dst_stage, dst_access) {
        emit(cmd, ss, sa, ds, da);
    }
}

pub(crate) fn uav_clear_masks(
    queue: QueueKind,
) -> (
    VkPipelineStageFlags2,
    VkAccessFlags2,
    VkPipelineStageFlags2,
    VkAccessFlags2,
) {
    let (src_stage, src_access) = mask_for_queue(
        queue,
        VK_PIPELINE_STAGE_2_CLEAR_BIT | VK_PIPELINE_STAGE_2_COPY_BIT,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_ACCESS_2_MEMORY_WRITE_BIT,
    );
    let (dst_stage, dst_access) = mask_for_queue(
        queue,
        VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT
            | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT
            | VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
        VK_ACCESS_2_SHADER_STORAGE_READ_BIT
            | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT
            | VK_ACCESS_2_TRANSFER_READ_BIT
            | VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_ACCESS_2_MEMORY_READ_BIT,
    );
    (src_stage, src_access, dst_stage, dst_access)
}

pub(crate) fn uav_clear_barrier(cmd: VkCommandBuffer, queue: QueueKind, dirty: &mut DirtyStages) {
    let (src_stage, src_access, dst_stage, dst_access) = uav_clear_masks(queue);
    if let Some((ss, sa, ds, da)) = dirty.prune_and_update(src_stage, src_access, dst_stage, dst_access) {
        emit(cmd, ss, sa, ds, da);
    }
}

/// Per-image barrier so RADV uses per-image L2 coherency (avoids `AC_BARRIER_INV_L2`/`INV_SMEM` on GFX12).
pub(crate) fn uav_clear_image_barrier(
    cmd: VkCommandBuffer,
    queue: QueueKind,
    image: u64,
    range: VkImageSubresourceRange,
    dirty: &mut DirtyStages,
) {
    let (src_stage, src_access, dst_stage, dst_access) = uav_clear_masks(queue);
    if let Some((ss, sa, ds, da)) = dirty.prune_image(src_stage, src_access, dst_stage, dst_access) {
        dirty.update_after_image_emit(ss);
        let img = image_barrier(ss, sa, ds, da, image, range);
        emit_images(cmd, &[img]);
    }
}

/// Offsets within `D3D12_TEXTURE_BARRIER`: the words are sync/access/layout, then the resource at 24 and flags at 56.
const TEXTURE_BARRIER_RESOURCE: usize = 24;
const TEXTURE_BARRIER_FLAGS: usize = 56;
const TEXTURE_BARRIER_LAYOUT_AFTER: usize = 20;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct D3d12TransitionBarrier {
    pub resource: This,
    pub subresource: u32,
    pub state_before: u32,
    pub state_after: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct D3d12ResourceBarrier {
    pub ty: u32,    // 0 = TRANSITION, 1 = ALIASING, 2 = UAV
    pub flags: u32, // 0 = NONE, 1 = BEGIN_ONLY, 2 = END_ONLY
    pub transition: D3d12TransitionBarrier,
}

const GRAPHICS_ONLY_STAGES: VkPipelineStageFlags2 = VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT
    | PRE_RASTERIZATION
    | VK_PIPELINE_STAGE_2_VERTEX_ATTRIBUTE_INPUT_BIT
    | VK_PIPELINE_STAGE_2_INDEX_INPUT_BIT
    | VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
    | VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT
    | VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT
    | VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT;

const GRAPHICS_ONLY_ACCESS: VkAccessFlags2 = VK_ACCESS_2_VERTEX_ATTRIBUTE_READ_BIT
    | VK_ACCESS_2_INDEX_READ_BIT
    | VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT
    | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT
    | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT
    | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT;

const COMPUTE_STAGES: VkPipelineStageFlags2 = VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT
    | VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT
    | VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR;

const COMPUTE_ACCESS_BASE: VkAccessFlags2 = VK_ACCESS_2_UNIFORM_READ_BIT
    | VK_ACCESS_2_SHADER_READ_BIT
    | VK_ACCESS_2_SHADER_WRITE_BIT
    | VK_ACCESS_2_SHADER_SAMPLED_READ_BIT
    | VK_ACCESS_2_SHADER_STORAGE_READ_BIT
    | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT
    | VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT;

const WRITE_ACCESS_BITS_BASE: VkAccessFlags2 = VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT
    | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT
    | VK_ACCESS_2_SHADER_WRITE_BIT
    | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT
    | VK_ACCESS_2_TRANSFER_WRITE_BIT
    | VK_ACCESS_2_MEMORY_WRITE_BIT;

#[inline]
fn compute_access_for(host_rt: bool) -> VkAccessFlags2 {
    if host_rt {
        COMPUTE_ACCESS_BASE
            | VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR
            | VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR
    } else {
        COMPUTE_ACCESS_BASE
    }
}

#[inline]
fn compute_access() -> VkAccessFlags2 {
    compute_access_for(crate::host_rt::active())
}

#[inline]
fn write_access_bits_for(host_rt: bool) -> VkAccessFlags2 {
    if host_rt {
        WRITE_ACCESS_BITS_BASE | VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR
    } else {
        WRITE_ACCESS_BITS_BASE
    }
}

#[inline]
fn write_access_bits() -> VkAccessFlags2 {
    write_access_bits_for(crate::host_rt::active())
}

#[inline]
fn uav_state_for(host_rt: bool) -> (VkPipelineStageFlags2, VkAccessFlags2, VkImageLayout) {
    let mut uav = state_to_vk_for(STATE_UNORDERED_ACCESS, host_rt);
    if host_rt {
        uav.0 |= VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR;
        uav.1 |= VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR
            | VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR;
    }
    uav
}

/// Destination accesses coherent through GL2 on GFX10+ (RADV's `through_l2`); others (CP indirect/index/transfer/host) must stay visible so deferred L2 writebacks flush first.
const THROUGH_L2_ACCESS: VkAccessFlags2 = VK_ACCESS_2_SHADER_READ_BIT
    | VK_ACCESS_2_SHADER_WRITE_BIT
    | VK_ACCESS_2_UNIFORM_READ_BIT
    | VK_ACCESS_2_SHADER_SAMPLED_READ_BIT
    | VK_ACCESS_2_SHADER_STORAGE_READ_BIT
    | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT
    | VK_ACCESS_2_VERTEX_ATTRIBUTE_READ_BIT
    | VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT
    | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT
    | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT
    | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT;

const PFP_DST_STAGES: VkPipelineStageFlags2 = VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT
    | VK_PIPELINE_STAGE_2_INDEX_INPUT_BIT
    | VK_PIPELINE_STAGE_2_CONDITIONAL_RENDERING_BIT_EXT;

/// Widens to `ALL_COMMANDS_BIT` when all stages mask away; adds `MEMORY_WRITE_BIT` (src) when a write is stripped, `MEMORY_READ_BIT` (dst) when stages widen or accesses are stripped.
pub(crate) fn mask_for_queue(
    queue: QueueKind,
    stage: VkPipelineStageFlags2,
    access: VkAccessFlags2,
    fallback_access: VkAccessFlags2,
) -> (VkPipelineStageFlags2, VkAccessFlags2) {
    let (mut masked_stage, mut masked_access) = match queue {
        QueueKind::Graphics => (stage, access),
        QueueKind::Compute => (stage & !GRAPHICS_ONLY_STAGES, access & !GRAPHICS_ONLY_ACCESS),
        QueueKind::Transfer => (
            stage & !(GRAPHICS_ONLY_STAGES | COMPUTE_STAGES),
            access & !(GRAPHICS_ONLY_ACCESS | compute_access()),
        ),
    };
    let stage_widened = stage != VK_PIPELINE_STAGE_2_NONE && masked_stage == VK_PIPELINE_STAGE_2_NONE;
    if stage_widened {
        masked_stage = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT;
    }
    let stripped_access = access & !masked_access;
    if fallback_access == VK_ACCESS_2_MEMORY_WRITE_BIT {
        if stripped_access & write_access_bits() != 0 {
            masked_access |= fallback_access;
        }
    } else if stage_widened || stripped_access != 0 {
        masked_access |= fallback_access;
    }
    (masked_stage, masked_access)
}

#[cfg(test)]
pub(crate) fn collect_resource_barriers(
    queue: QueueKind,
    barriers: &[D3d12ResourceBarrier],
) -> (
    VkPipelineStageFlags2,
    VkAccessFlags2,
    VkPipelineStageFlags2,
    VkAccessFlags2,
) {
    let mut src_stage = VK_PIPELINE_STAGE_2_NONE;
    let mut src_access = VK_ACCESS_2_NONE;
    let mut dst_stage = VK_PIPELINE_STAGE_2_NONE;
    let mut dst_access = VK_ACCESS_2_NONE;
    for b in barriers {
        if b.flags == 1 {
            continue;
        }
        let ((ss, sa, _), (ds, da, _)) = match b.ty {
            0 => (state_to_vk(b.transition.state_before), state_to_vk(b.transition.state_after)),
            2 => {
                let uav = uav_state_for(crate::host_rt::active());
                (uav, uav)
            }
            _ => (state_to_vk(STATE_COMMON), state_to_vk(STATE_COMMON)),
        };
        let (ss, sa) = mask_for_queue(queue, ss, sa, VK_ACCESS_2_MEMORY_WRITE_BIT);
        let (ds, da) = mask_for_queue(queue, ds, da, VK_ACCESS_2_MEMORY_READ_BIT);
        src_stage |= ss;
        src_access |= sa;
        dst_stage |= ds;
        dst_access |= da;
    }
    (src_stage, src_access, dst_stage, dst_access)
}

pub(crate) fn record_resource_barriers(
    cmd: VkCommandBuffer,
    queue: QueueKind,
    barriers: &[D3d12ResourceBarrier],
    dirty: &mut DirtyStages,
) {
    gather(cmd, dirty, |gathered| {
        for b in barriers {
            if b.flags == 1 {
                continue;
            }
            let ((ss, sa, _), (ds, da, _)) = match b.ty {
                0 => (state_to_vk(b.transition.state_before), state_to_vk(b.transition.state_after)),
                2 => {
                    let uav = uav_state_for(crate::host_rt::active());
                    (uav, uav)
                }
                _ => (state_to_vk(STATE_COMMON), state_to_vk(STATE_COMMON)),
            };
            let (ss, mut sa) = mask_for_queue(queue, ss, sa, VK_ACCESS_2_MEMORY_WRITE_BIT);
            let (ds, mut da) = mask_for_queue(queue, ds, da, VK_ACCESS_2_MEMORY_READ_BIT);
            let transition = b.ty == 0 && b.transition.state_before != STATE_COMMON;
            if transition && sa != VK_ACCESS_2_NONE && (sa & write_access_bits()) == 0 {
                sa = VK_ACCESS_2_NONE;
                da &= !THROUGH_L2_ACCESS;
            }
            if transition {
                gathered.texture(b.transition.resource, (ss, sa, ds, da));
            } else {
                gathered.global((ss, sa, ds, da));
            }
        }
        true
    });
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct D3d12BarrierGroup {
    pub ty: u32, // 0 = GLOBAL, 1 = TEXTURE, 2 = BUFFER
    pub count: u32,
    pub ptr: *const u8,
}

pub(crate) const GLOBAL_BARRIER_BYTES: usize = 16;
pub(crate) const TEXTURE_BARRIER_BYTES: usize = 64;
pub(crate) const BUFFER_BARRIER_BYTES: usize = 40;

#[derive(Clone, Copy, Default)]
pub(crate) struct PausedPass<'a> {
    pub color_fallback: bool,
    pub depth_fallback: bool,
    pub images: &'a [(u64, VkImageSubresourceRange, bool)],
}

/// Giving RADV the `VkImage` lets `radv_image_is_l2_coherent` skip full-L2 writeback+invalidate (all images on GFX12, pipe-aligned on GFX10/11).
fn texture_image_barrier_eligible(
    before_access: VkAccessFlags2,
    after_access: VkAccessFlags2,
    aspect: u32,
    allow_uav: bool,
) -> bool {
    const SHADER_WRITES: VkAccessFlags2 =
        VK_ACCESS_2_SHADER_WRITE_BIT | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT;
    const ATT_READS: VkAccessFlags2 =
        VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT;
    // If a shader wrote a texture (possibly through a depth/stencil twin) and the destination reads
    // it as an attachment, keep it on VkMemoryBarrier2 so RADV's dst CB/DB flush stays active even
    // when the attachment image lacks VK_IMAGE_USAGE_STORAGE_BIT.
    if before_access & SHADER_WRITES != 0 && after_access & ATT_READS != 0 {
        return false;
    }
    // Only pass images that actually have VK_IMAGE_USAGE_STORAGE_BIT for SHADER_WRITE barriers:
    // otherwise RADV treats a non-storage image with SHADER_WRITE as a meta op and emits an extra
    // CB/DB flush.
    if before_access & SHADER_WRITES != 0 && (aspect != VK_IMAGE_ASPECT_COLOR_BIT || !allow_uav) {
        return false;
    }
    true
}

#[derive(Clone, Copy)]
struct Texture {
    image: u64,
    range: VkImageSubresourceRange,
    allow_uav: bool,
}

fn texture(res: This) -> Option<Texture> {
    let made = crate::resource::made(res)?;
    if made.desc.dimension < 2 {
        return None;
    }
    let (native, _) = super::textures::lookup(made.address, &made.desc)?;
    if native.image == 0 {
        return None;
    }
    let layer_count = if made.desc.dimension == 4 { 1 } else { native.array_layers.max(1) };
    Some(Texture {
        image: native.image,
        range: VkImageSubresourceRange {
            aspect_mask: backend::vk_format_aspect(native.format),
            base_mip_level: 0,
            level_count: native.mip_levels.max(1),
            base_array_layer: 0,
            layer_count,
        },
        allow_uav: made.desc.flags & 0x4 != 0,
    })
}

type Masks = (VkPipelineStageFlags2, VkAccessFlags2, VkPipelineStageFlags2, VkAccessFlags2);

const NO_MASKS: Masks = (VK_PIPELINE_STAGE_2_NONE, VK_ACCESS_2_NONE, VK_PIPELINE_STAGE_2_NONE, VK_ACCESS_2_NONE);

const IMAGE_BLIND_DST_ACCESS: VkAccessFlags2 =
    VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT | VK_ACCESS_2_INDEX_READ_BIT | VK_ACCESS_2_TRANSFER_WRITE_BIT;

const TEXTURES_KEPT: usize = 32;

fn image_blind((_, src_access, _, dst_access): Masks) -> bool {
    src_access == VK_ACCESS_2_NONE && dst_access & !IMAGE_BLIND_DST_ACCESS == 0
}

struct Scratch {
    images: Vec<VkImageMemoryBarrier2>,
    textures: Vec<(usize, Option<Texture>, Option<usize>)>,
}

thread_local! {
    static SCRATCH: std::cell::RefCell<Scratch> =
        const { std::cell::RefCell::new(Scratch { images: Vec::new(), textures: Vec::new() }) };
}

struct Gather<'a> {
    cmd: VkCommandBuffer,
    snap: DirtyStages,
    unlooked: bool,
    mem: Option<Masks>,
    img_ss: VkPipelineStageFlags2,
    images: &'a mut Vec<VkImageMemoryBarrier2>,
    textures: &'a mut Vec<(usize, Option<Texture>, Option<usize>)>,
}

impl Gather<'_> {
    fn global(&mut self, (ss, sa, ds, da): Masks) {
        let mem = self.mem.get_or_insert(NO_MASKS);
        mem.0 |= ss;
        mem.1 |= sa;
        mem.2 |= ds;
        mem.3 |= da;
    }

    fn texture(&mut self, res: This, masks: Masks) {
        if self.cmd == 0 || res.is_null() || (self.unlooked && image_blind(masks)) {
            self.global(masks);
            return;
        }
        let key = res as usize;
        let slot = match self.textures.iter().position(|t| t.0 == key) {
            Some(k) => Some(k),
            None if self.textures.len() < TEXTURES_KEPT => {
                self.textures.push((key, texture(res), None));
                Some(self.textures.len() - 1)
            }
            None => None,
        };
        let (found, into) = match slot {
            Some(k) => (self.textures[k].1, self.textures[k].2),
            None => (texture(res), None),
        };
        match found.filter(|t| texture_image_barrier_eligible(masks.1, masks.3, t.range.aspect_mask, t.allow_uav)) {
            Some(t) => {
                let at = self.image(masks, t.image, t.range, into);
                if let (Some(k), Some(at)) = (slot, at) {
                    self.textures[k].2 = Some(at);
                }
            }
            None => self.global(masks),
        }
    }

    fn image(&mut self, (bs, ba, bd, bda): Masks, image: u64, range: VkImageSubresourceRange, into: Option<usize>) -> Option<usize> {
        let (ss, sa, ds, da) = self.snap.prune_image(bs, ba, bd, bda)?;
        self.img_ss |= ss;
        if let Some(at) = into
            && let Some(b) = self.images.get_mut(at)
        {
            b.src_stage_mask |= ss;
            b.src_access_mask |= sa;
            b.dst_stage_mask |= ds;
            b.dst_access_mask |= da;
            return Some(at);
        }
        self.images.push(image_barrier(ss, sa, ds, da, image, range));
        Some(self.images.len() - 1)
    }

    fn emit(self, dirty: &mut DirtyStages) {
        let mem = self.mem.and_then(|(ss, sa, ds, da)| self.snap.prune(ss, sa, ds, da)).map(|(ss, sa, ds, da)| VkMemoryBarrier2 {
            s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
            p_next: std::ptr::null(),
            src_stage_mask: ss,
            src_access_mask: sa,
            dst_stage_mask: ds,
            dst_access_mask: da,
        });
        if mem.is_none() && self.images.is_empty() {
            return;
        }
        if let Some(m) = &mem {
            dirty.update_after_emit(m.src_stage_mask, m.src_access_mask);
        }
        if self.img_ss != VK_PIPELINE_STAGE_2_NONE {
            dirty.update_after_image_emit(self.img_ss);
        }
        emit_dependency(self.cmd, mem, self.images);
    }
}

fn gather(cmd: VkCommandBuffer, dirty: &mut DirtyStages, fill: impl FnOnce(&mut Gather<'_>) -> bool) -> bool {
    SCRATCH.with_borrow_mut(|scratch| {
        scratch.images.clear();
        scratch.textures.clear();
        let mut gathered = Gather {
            cmd,
            snap: *dirty,
            unlooked: backend::texture_sweep_policy().is_none(),
            mem: None,
            img_ss: VK_PIPELINE_STAGE_2_NONE,
            images: &mut scratch.images,
            textures: &mut scratch.textures,
        };
        if !fill(&mut gathered) {
            return false;
        }
        gathered.emit(dirty);
        true
    })
}

/// `D3D12_BARRIER_SUBRESOURCE_RANGE` starts at 32 in `D3D12_TEXTURE_BARRIER`: six words.
const TEXTURE_BARRIER_SUBRESOURCES: usize = 32;
const TEXTURE_BARRIER_FLAG_DISCARD: u32 = 0x1;
const ALL_SUBRESOURCES: u32 = 0xffff_ffff;

fn barrier_subresources(words: [u32; 6], mips: u32, layers: u32) -> Option<(u32, u32, u32, u32)> {
    let [index_or_first_mip, num_mips, first_layer, num_layers, first_plane, num_planes] = words;
    if mips == 0 || layers == 0 {
        return None;
    }
    if num_mips == 0 {
        if index_or_first_mip == ALL_SUBRESOURCES {
            return Some((0, mips, 0, layers));
        }
        let (mip, slice) = (index_or_first_mip % mips, index_or_first_mip / mips);
        return (slice < layers).then_some((mip, 1, slice, 1));
    }
    if first_plane != 0 || num_planes == 0 || index_or_first_mip >= mips || first_layer >= layers {
        return None;
    }
    let level_count = num_mips.min(mips - index_or_first_mip);
    let layer_count = num_layers.max(1).min(layers - first_layer);
    Some((index_or_first_mip, level_count, first_layer, layer_count))
}

struct Discard {
    image: u64,
    range: VkImageSubresourceRange,
    native: std::sync::Arc<crate::vk::NativeImage>,
    /// The range is every mip and layer of the image.
    whole: bool,
    layout_after: u32,
    /// What `dev.discard_zero` does with it, and the class table's row for its class.
    act: super::discard_zero::Act,
    row: Option<(u32, bool)>,
}

impl Discard {
    fn mips_layers(&self) -> (u32, u32, u32, u32) {
        let r = self.range;
        (r.base_mip_level, r.level_count, r.base_array_layer, r.layer_count)
    }
}

fn discard_target(entry: *const u8) -> Option<Discard> {
    let res = unsafe { entry.add(TEXTURE_BARRIER_RESOURCE).cast::<This>().read_unaligned() };
    let made = crate::resource::made(res)?;
    if made.desc.dimension < 2 {
        return None;
    }
    let (handle, image) = super::textures::lookup_kept(made.address, &made.desc)?;
    if handle.image == 0 || image.image != handle.image {
        return None;
    }
    let f = &image.format_info;
    if f.is_depth_stencil() || f.is_compressed || backend::vk_format_aspect(handle.format) != VK_IMAGE_ASPECT_COLOR_BIT {
        return None;
    }
    if image.effective_usage & crate::vk::ffi::VK_IMAGE_USAGE_TRANSFER_DST_BIT == 0 {
        return None;
    }
    let title = backend::VkBackend::native_image_desc(&made.desc)?;
    let (mips, layers) = (handle.mip_levels, handle.array_layers);
    if (mips, layers) != (title.mip_levels, title.array_layers) {
        return None;
    }
    let words: [u32; 6] = std::array::from_fn(|i| unsafe {
        entry.add(TEXTURE_BARRIER_SUBRESOURCES + 4 * i).cast::<u32>().read_unaligned()
    });
    let (base_mip_level, level_count, base_array_layer, layer_count) =
        barrier_subresources(words, mips, layers)?;
    let layout_after = unsafe { entry.add(TEXTURE_BARRIER_LAYOUT_AFTER).cast::<u32>().read_unaligned() };
    let (act, row) = super::discard_zero::act(&image, layout_after);
    Some(Discard {
        image: handle.image,
        range: VkImageSubresourceRange {
            aspect_mask: VK_IMAGE_ASPECT_COLOR_BIT,
            base_mip_level,
            level_count,
            base_array_layer,
            layer_count,
        },
        whole: (base_mip_level, level_count, base_array_layer, layer_count) == (0, mips, 0, layers),
        native: image,
        layout_after,
        act,
        row,
    })
}

/// The discards the call zeroes (or poisons), and under `dev.discard_tally` those `need` leaves alone too.
fn discards(groups: &[D3d12BarrierGroup], queue: QueueKind) -> (Vec<Discard>, Vec<Discard>) {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    for g in groups {
        if g.ty != 1 || g.ptr.is_null() || g.count == 0 || g.count > MOST_READ {
            continue;
        }
        for k in 0..g.count as usize {
            // SAFETY: the title passes `count` texture barriers of `TEXTURE_BARRIER_BYTES` each.
            let entry = unsafe { g.ptr.add(k * TEXTURE_BARRIER_BYTES) };
            if unsafe { entry.add(TEXTURE_BARRIER_FLAGS).cast::<u32>().read_unaligned() } & TEXTURE_BARRIER_FLAG_DISCARD == 0 {
                continue;
            }
            if queue != QueueKind::Transfer
                && let Some(d) = discard_target(entry)
            {
                if d.act != super::discard_zero::Act::Skip {
                    out.push(d);
                } else if super::discard_zero::tally_on() {
                    skipped.push(d);
                }
            }
        }
    }
    (out, skipped)
}

fn clear_discards(cmd: VkCommandBuffer, discards: &[Discard], dirty: &mut DirtyStages, cleared: &mut Vec<u64>) {
    let Some(vk) = backend::get() else {
        return;
    };
    let zero = VkClearColorValue { uint32: [0; 4] };
    let poison = VkClearColorValue { float32: [super::discard_zero::POISON; 4] };
    let (mut src_stage, mut src_access) = (VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_MEMORY_WRITE_BIT);
    for (i, d) in discards.iter().enumerate() {
        if i > 0 {
            emit(
                cmd,
                VK_PIPELINE_STAGE_2_CLEAR_BIT,
                VK_ACCESS_2_TRANSFER_WRITE_BIT,
                VK_PIPELINE_STAGE_2_CLEAR_BIT,
                VK_ACCESS_2_TRANSFER_WRITE_BIT,
            );
        }
        let to_general = VkImageMemoryBarrier2 {
            old_layout: VK_IMAGE_LAYOUT_UNDEFINED,
            ..image_barrier(src_stage, src_access, VK_PIPELINE_STAGE_2_CLEAR_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT, d.image, d.range)
        };
        emit_images(cmd, &[to_general]);
        (src_stage, src_access) = (VK_PIPELINE_STAGE_2_CLEAR_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT);
        let value = if d.act == super::discard_zero::Act::Poison { &poison } else { &zero };
        unsafe { (vk.fns.cmd_clear_color_image)(cmd, d.image, VK_IMAGE_LAYOUT_GENERAL, value, 1, &d.range) };
        cleared.push(d.image);
    }
    close_zeroing(cmd, dirty);
}

/// What every zeroing ends with: the writes of its clears and fills are done before anything recorded after it.
fn close_zeroing(cmd: VkCommandBuffer, dirty: &mut DirtyStages) {
    dirty.mark(DirtyStages::TRANSFER);
    if let Some((ss, sa, ds, da)) = dirty.prune_and_update(
        VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
    ) {
        emit(cmd, ss, sa, ds, da);
    }
}

pub(crate) fn record_barrier_groups(
    cmd: VkCommandBuffer,
    groups: &[D3d12BarrierGroup],
    queue: QueueKind,
    paused: PausedPass<'_>,
    dirty: &mut DirtyStages,
    cleared: &mut Vec<u64>,
) {
    if !groups.iter().any(|g| g.count != 0 && !g.ptr.is_null()) {
        return;
    }
    let (discards, skipped) = if cmd != 0 { discards(groups, queue) } else { (Vec::new(), Vec::new()) };
    if discards.is_empty() && !skipped.is_empty() {
        tally(&[], &skipped, &[], (0, 0));
    }
    if discards.is_empty() {
        let mask_queue = |stages: VkPipelineStageFlags2, access: VkAccessFlags2| match queue {
            QueueKind::Graphics => (stages, access),
            QueueKind::Compute => (stages & !GRAPHICS_ONLY_STAGES, access & !GRAPHICS_ONLY_ACCESS),
            QueueKind::Transfer => (
                stages & !(GRAPHICS_ONLY_STAGES | COMPUTE_STAGES),
                access & !(GRAPHICS_ONLY_ACCESS | compute_access()),
            ),
        };
        let precise = gather(cmd, dirty, |gathered| {
            for g in groups {
                if g.ptr.is_null() || g.count == 0 {
                    continue;
                }
                let stride = match g.ty {
                    0 => GLOBAL_BARRIER_BYTES,
                    1 => TEXTURE_BARRIER_BYTES,
                    2 => BUFFER_BARRIER_BYTES,
                    _ => return false,
                };
                if g.count > MOST_READ {
                    return false;
                }
                for k in 0..g.count as usize {
                    // SAFETY: the title passes groups of `count` barriers of `stride` bytes.
                    let entry_ptr = unsafe { g.ptr.add(k * stride) };
                    let words = entry_ptr.cast::<u32>();
                    let sync_before = unsafe { words.add(0).read_unaligned() };
                    let sync_after = unsafe { words.add(1).read_unaligned() };
                    let access_before = unsafe { words.add(2).read_unaligned() };
                    let access_after = unsafe { words.add(3).read_unaligned() };
                    if sync_before == 0 || sync_after == 0 {
                        return false;
                    }
                    let (Some(raw_bs), Some(raw_as), Some(raw_ba), Some(raw_aa)) = (
                        enhanced_stages(sync_before, access_before),
                        enhanced_stages(sync_after, access_after),
                        enhanced_access(access_before),
                        enhanced_access(access_after),
                    ) else {
                        return false;
                    };
                    let (bs, mut ba) = mask_queue(raw_bs, raw_ba);
                    let (ds, mut da) = mask_queue(raw_as, raw_aa);
                    if bs == VK_PIPELINE_STAGE_2_NONE || ds == VK_PIPELINE_STAGE_2_NONE {
                        return false;
                    }
                    if access_before != ACCESS_NO_ACCESS
                        && ba != VK_ACCESS_2_NONE
                        && (ba & write_access_bits()) == 0
                    {
                        ba = VK_ACCESS_2_NONE;
                        da &= !THROUGH_L2_ACCESS;
                    }
                    if g.ty == 1 {
                        let res = unsafe { entry_ptr.add(TEXTURE_BARRIER_RESOURCE).cast::<This>().read_unaligned() };
                        gathered.texture(res, (bs, ba, ds, da));
                    } else {
                        gathered.global((bs, ba, ds, da));
                    }
                }
            }
            for &(image, range, is_depth) in paused.images {
                let masks = if is_depth {
                    let depth_stages = VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
                        | VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT;
                    (
                        depth_stages,
                        VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT,
                        depth_stages,
                        VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT
                            | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT,
                    )
                } else {
                    (
                        VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                        VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
                        VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                        VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT
                            | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
                    )
                };
                gathered.image(masks, image, range, None);
            }
            if paused.color_fallback || paused.depth_fallback {
                let (ss, sa, ds, da) = gathered.mem.unwrap_or(NO_MASKS);
                gathered.mem = Some(with_paused_pass(ss, sa, ds, da, paused.color_fallback, paused.depth_fallback));
            }
            true
        });
        if precise {
            return;
        }
    }
    let mode = crate::settings::settings().discard.zero;
    if discards.is_empty() || mode == DiscardZero::Each {
        full_barrier(cmd);
        dirty.clear_all();
        if !discards.is_empty() {
            clear_discards(cmd, &discards, dirty, cleared);
        }
        if super::discard_zero::tally_on() && !discards.is_empty() {
            tally(&discards, &skipped, &[], (0, 0));
        }
        return;
    }
    let gfx12 = backend::get().is_some_and(|vk| vk.host_gfx == pengvin_shader::HostGfx::Gfx12);
    // A poisoned range goes by a clear: its value is then right in every format.
    let spans: Vec<Option<(u64, u64)>> = discards.iter().map(|d| if d.act == super::discard_zero::Act::Poison { None } else { fill_span(d, gfx12) }).collect();
    let filled = zero_discards_filled(cmd, &discards, &spans, dirty, cleared);
    if super::discard_zero::tally_on() {
        tally(&discards, &skipped, &spans, filled);
    }
}

fn tally(discards: &[Discard], skipped: &[Discard], spans: &[Option<(u64, u64)>], (fills, fill_bytes): (u64, u64)) {
    let seen: Vec<super::discard_zero::Seen<'_>> = discards
        .iter()
        .enumerate()
        .map(|(i, d)| (d, spans.get(i).is_some_and(Option::is_some)))
        .chain(skipped.iter().map(|d| (d, false)))
        .map(|(d, filled)| super::discard_zero::Seen { image: &d.native, range: d.mips_layers(), act: d.act, row: d.row, filled, layout_after: d.layout_after })
        .collect();
    let clears = discards.len() as u64 - spans.iter().filter(|s| s.is_some()).count() as u64;
    super::discard_zero::seen(&seen, fills, fill_bytes, clears);
}

/// The bytes at title addresses `fill` and `need` zero `d` through, `None` where it is cleared. Only on a GFX12 host:
/// there the driver keeps nothing but texels in a colour image's binding (no DCC keys, CMASK or FMASK), so zero bytes
/// are zero texels in every mip and layer whatever the tiling.
fn fill_span(d: &Discard, gfx12: bool) -> Option<(u64, u64)> {
    if !gfx12 {
        return None;
    }
    let at = super::discard_zero::host_span(&d.native).filter(|span| span.0 == 0).map(|span| span.1);
    let (start, end) = super::discard_zero::fill_span(d.whole, at, d.native.memory_size)?;
    let bytes = end - start;
    (crate::um::mapped(start as usize, bytes as usize) && crate::um::identity_buffer_at(start, bytes).is_some()).then_some((start, end))
}

/// `fill` and `need`: every range `fill_span` takes is zeroed through its bytes at the title address: the spans
/// sorted, touching and overlapping ones made one, one `vkCmdFillBuffer` of zero each, behind the call's full barrier
/// and with no barrier between them (they write one value). The other ranges are cleared (to zero, or to the poison),
/// in runs: a run is ranges whose bindings are known and share no byte with each other, and the first run also shares
/// none with a fill, so its `UNDEFINED -> GENERAL` barriers ride on the full barrier and its clears follow the fills
/// with nothing between; a range whose binding is unknown, or meets a fill or a range of the run so far, starts the
/// next run behind a dependency on every fill and clear before it. The same closing dependency as `each` follows.
/// Returns the fills made and their bytes.
fn zero_discards_filled(cmd: VkCommandBuffer, discards: &[Discard], spans: &[Option<(u64, u64)>], dirty: &mut DirtyStages, cleared: &mut Vec<u64>) -> (u64, u64) {
    let Some(vk) = backend::get() else {
        full_barrier(cmd);
        dirty.clear_all();
        return (0, 0);
    };
    let fits = |start: u64, end: u64| crate::um::identity_buffer_at(start, end - start).is_some();
    let fills = super::discard_zero::merged(spans.iter().flatten().copied().collect(), fits);
    let buffers: Option<Vec<(u64, u64, u64)>> = fills
        .iter()
        .map(|&(start, end)| crate::um::identity_buffer_at(start, end - start).map(|(buffer, offset)| (buffer, offset, end - start)))
        .collect();
    // `fill_span` found a buffer for every span and `merged` joins only what one buffer takes: without them, as `each`.
    let Some(buffers) = buffers else {
        full_barrier(cmd);
        dirty.clear_all();
        clear_discards(cmd, discards, dirty, cleared);
        return (0, 0);
    };
    let rest: Vec<&Discard> = discards.iter().zip(spans).filter(|(_, span)| span.is_none()).map(|(d, _)| d).collect();
    // A binding that meets a fill is as good as unknown: its range waits for the fills in a run of its own.
    let bindings: Vec<Option<(u64, u64, u64)>> = rest
        .iter()
        .map(|d| super::discard_zero::host_span(&d.native).filter(|&b| !fills.iter().any(|&(start, end)| super::discard_zero::meet(Some(b), Some((0, start, end))))))
        .collect();
    let runs = super::discard_zero::runs_apart(rest.len(), |j, k| super::discard_zero::meet(bindings[j], bindings[k]));
    let beside = runs.first().is_some_and(|run| bindings[run.start].is_some());
    let to_general = |d: &Discard, stage: VkPipelineStageFlags2, access: VkAccessFlags2| VkImageMemoryBarrier2 {
        old_layout: VK_IMAGE_LAYOUT_UNDEFINED,
        ..image_barrier(stage, access, VK_PIPELINE_STAGE_2_CLEAR_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT, d.image, d.range)
    };
    let full = VkMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        src_access_mask: VK_ACCESS_2_MEMORY_WRITE_BIT,
        dst_stage_mask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        dst_access_mask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
    };
    let first: Vec<VkImageMemoryBarrier2> = if beside {
        rest[runs[0].clone()].iter().map(|d| to_general(d, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_MEMORY_WRITE_BIT)).collect()
    } else {
        Vec::new()
    };
    emit_dependency(cmd, Some(full), &first);
    dirty.clear_all();
    for &(buffer, offset, bytes) in &buffers {
        // SAFETY: `cmd` is open outside a render pass; `offset..offset + bytes` lies in the identity buffer, both multiples of four.
        unsafe { (vk.fns.cmd_fill_buffer)(cmd, buffer, offset, bytes, 0) };
    }
    for (d, _) in discards.iter().zip(spans).filter(|(_, span)| span.is_some()) {
        cleared.push(d.image);
    }
    let zero = VkClearColorValue { uint32: [0; 4] };
    let poison = VkClearColorValue { float32: [super::discard_zero::POISON; 4] };
    for (k, run) in runs.into_iter().enumerate() {
        if k > 0 || !beside {
            let after = VkMemoryBarrier2 {
                s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                p_next: std::ptr::null(),
                src_stage_mask: VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                src_access_mask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                dst_stage_mask: VK_PIPELINE_STAGE_2_CLEAR_BIT,
                dst_access_mask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
            };
            let images: Vec<VkImageMemoryBarrier2> =
                rest[run.clone()].iter().map(|d| to_general(d, VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT)).collect();
            emit_dependency(cmd, Some(after), &images);
        }
        for d in &rest[run] {
            let value = if d.act == super::discard_zero::Act::Poison { &poison } else { &zero };
            // SAFETY: `cmd` is open outside a render pass; the image is live and in GENERAL after the barrier above.
            unsafe { (vk.fns.cmd_clear_color_image)(cmd, d.image, VK_IMAGE_LAYOUT_GENERAL, value, 1, &d.range) };
            cleared.push(d.image);
        }
    }
    close_zeroing(cmd, dirty);
    (fills.len() as u64, buffers.iter().map(|b| b.2).sum())
}

fn with_paused_pass(
    mut src_stage: VkPipelineStageFlags2,
    mut src_access: VkAccessFlags2,
    mut dst_stage: VkPipelineStageFlags2,
    mut dst_access: VkAccessFlags2,
    paused_color: bool,
    paused_depth: bool,
) -> (VkPipelineStageFlags2, VkAccessFlags2, VkPipelineStageFlags2, VkAccessFlags2) {
    if paused_color {
        src_stage |= VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT;
        src_access |= VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT;
        dst_stage |= VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT;
        dst_access |=
            VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT;
    }
    if paused_depth {
        let depth_stages = VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
            | VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT;
        src_stage |= depth_stages;
        src_access |= VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT;
        dst_stage |= depth_stages;
        dst_access |= VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT
            | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT;
    }
    (src_stage, src_access, dst_stage, dst_access)
}

const PRE_RASTERIZATION: VkPipelineStageFlags2 = 1 << 38;

const ACCESS_VERTEX_BUFFER: u32 = 0x1;
const ACCESS_CONSTANT_BUFFER: u32 = 0x2;
const ACCESS_INDEX_BUFFER: u32 = 0x4;
const ACCESS_RENDER_TARGET: u32 = 0x8;
const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
const ACCESS_SHADER_RESOURCE: u32 = 0x80;
const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
const ACCESS_COPY_DEST: u32 = 0x400;
const ACCESS_COPY_SOURCE: u32 = 0x800;
const ACCESS_RESOLVE_DEST: u32 = 0x1000;
const ACCESS_RESOLVE_SOURCE: u32 = 0x2000;
const ACCESS_NO_ACCESS: u32 = 0x8000_0000;

fn enhanced_stages(sync: u32, access: u32) -> Option<VkPipelineStageFlags2> {
    const DRAW: u32 = 0x2;
    const INDEX_INPUT: u32 = 0x4;
    const VERTEX_SHADING: u32 = 0x8;
    const PIXEL_SHADING: u32 = 0x10;
    const DEPTH_STENCIL: u32 = 0x20;
    const RENDER_TARGET: u32 = 0x40;
    const COMPUTE_SHADING: u32 = 0x80;
    const COPY: u32 = 0x200;
    const RESOLVE: u32 = 0x400;
    const EXECUTE_INDIRECT: u32 = 0x800;
    const ALL_SHADING: u32 = 0x1000;
    const NON_PIXEL_SHADING: u32 = 0x2000;
    const CLEAR_UAV: u32 = 0x8000;
    const KNOWN: u32 = DRAW
        | INDEX_INPUT
        | VERTEX_SHADING
        | PIXEL_SHADING
        | DEPTH_STENCIL
        | RENDER_TARGET
        | COMPUTE_SHADING
        | COPY
        | RESOLVE
        | EXECUTE_INDIRECT
        | ALL_SHADING
        | NON_PIXEL_SHADING
        | CLEAR_UAV;

    if sync & !KNOWN != 0 {
        return None;
    }
    let mut stages = VK_PIPELINE_STAGE_2_NONE;
    if sync & DRAW != 0 {
        stages |= VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT;
    }
    if sync & INDEX_INPUT != 0 {
        stages |= VK_PIPELINE_STAGE_2_INDEX_INPUT_BIT;
    }
    if sync & (VERTEX_SHADING | ALL_SHADING | NON_PIXEL_SHADING) != 0 {
        stages |= PRE_RASTERIZATION;
        if access != ACCESS_NO_ACCESS && access & ACCESS_VERTEX_BUFFER != 0 {
            stages |= VK_PIPELINE_STAGE_2_VERTEX_ATTRIBUTE_INPUT_BIT;
        }
    }
    if sync & (PIXEL_SHADING | ALL_SHADING) != 0 {
        stages |= VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT;
    }
    if sync & DEPTH_STENCIL != 0 {
        stages |= VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
            | VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT;
    }
    if sync & RENDER_TARGET != 0 {
        stages |= VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT;
    }
    if sync & (COMPUTE_SHADING | ALL_SHADING | NON_PIXEL_SHADING) != 0 {
        stages |= VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT;
    }
    if sync & COPY != 0 {
        stages |= VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT;
    }
    if sync & RESOLVE != 0 {
        stages |= VK_PIPELINE_STAGE_2_RESOLVE_BIT;
    }
    if sync & EXECUTE_INDIRECT != 0 {
        stages |= VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT;
    }
    if sync & CLEAR_UAV != 0 {
        stages |= VK_PIPELINE_STAGE_2_CLEAR_BIT
            | VK_PIPELINE_STAGE_2_COPY_BIT
            | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT;
    }
    Some(stages)
}

fn enhanced_access(access: u32) -> Option<VkAccessFlags2> {
    const KNOWN: u32 = ACCESS_VERTEX_BUFFER
        | ACCESS_CONSTANT_BUFFER
        | ACCESS_INDEX_BUFFER
        | ACCESS_RENDER_TARGET
        | ACCESS_UNORDERED_ACCESS
        | ACCESS_DEPTH_STENCIL_WRITE
        | ACCESS_DEPTH_STENCIL_READ
        | ACCESS_SHADER_RESOURCE
        | ACCESS_INDIRECT_ARGUMENT
        | ACCESS_COPY_DEST
        | ACCESS_COPY_SOURCE
        | ACCESS_RESOLVE_DEST
        | ACCESS_RESOLVE_SOURCE;

    if access == ACCESS_NO_ACCESS {
        return Some(VK_ACCESS_2_NONE);
    }
    if access == 0 || access & !KNOWN != 0 {
        return None;
    }
    let mut flags = VK_ACCESS_2_NONE;
    if access & ACCESS_VERTEX_BUFFER != 0 {
        flags |= VK_ACCESS_2_VERTEX_ATTRIBUTE_READ_BIT;
    }
    if access & ACCESS_CONSTANT_BUFFER != 0 {
        flags |= VK_ACCESS_2_UNIFORM_READ_BIT | VK_ACCESS_2_SHADER_READ_BIT;
    }
    if access & ACCESS_INDEX_BUFFER != 0 {
        flags |= VK_ACCESS_2_INDEX_READ_BIT;
    }
    if access & ACCESS_RENDER_TARGET != 0 {
        flags |= VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT;
    }
    if access & ACCESS_UNORDERED_ACCESS != 0 {
        flags |= VK_ACCESS_2_SHADER_READ_BIT | VK_ACCESS_2_SHADER_WRITE_BIT;
    }
    if access & ACCESS_DEPTH_STENCIL_WRITE != 0 {
        flags |= VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT
            | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT;
    }
    if access & ACCESS_DEPTH_STENCIL_READ != 0 {
        flags |= VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT;
    }
    if access & ACCESS_SHADER_RESOURCE != 0 {
        flags |= VK_ACCESS_2_SHADER_READ_BIT;
    }
    if access & ACCESS_INDIRECT_ARGUMENT != 0 {
        flags |= VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT;
    }
    if access & (ACCESS_COPY_DEST | ACCESS_RESOLVE_DEST) != 0 {
        flags |= VK_ACCESS_2_TRANSFER_WRITE_BIT;
    }
    if access & (ACCESS_COPY_SOURCE | ACCESS_RESOLVE_SOURCE) != 0 {
        flags |= VK_ACCESS_2_TRANSFER_READ_BIT;
    }
    Some(flags)
}

#[cfg(test)]
pub(crate) fn enhanced_dependency(
    words: &[[u32; 7]],
    queue: QueueKind,
) -> Option<(
    VkPipelineStageFlags2,
    VkAccessFlags2,
    VkPipelineStageFlags2,
    VkAccessFlags2,
)> {
    let (mut src_stage, mut src_access, mut dst_stage, mut dst_access) = (
        VK_PIPELINE_STAGE_2_NONE,
        VK_ACCESS_2_NONE,
        VK_PIPELINE_STAGE_2_NONE,
        VK_ACCESS_2_NONE,
    );
    let mut had_no_access_before = false;
    let mask_queue = |stages: VkPipelineStageFlags2, access: VkAccessFlags2| match queue {
        QueueKind::Graphics => (stages, access),
        QueueKind::Compute => (stages & !GRAPHICS_ONLY_STAGES, access & !GRAPHICS_ONLY_ACCESS),
        QueueKind::Transfer => (
            stages & !(GRAPHICS_ONLY_STAGES | COMPUTE_STAGES),
            access & !(GRAPHICS_ONLY_ACCESS | compute_access()),
        ),
    };
    for &[ty, sync_before, sync_after, access_before, access_after, ..] in words {
        if ty > 2 || sync_before == 0 || sync_after == 0 {
            return None;
        }
        if access_before == ACCESS_NO_ACCESS {
            had_no_access_before = true;
        }
        let raw_before_access = enhanced_access(access_before)?;
        let raw_after_access = enhanced_access(access_after)?;
        let (before_stage, before_access) =
            mask_queue(enhanced_stages(sync_before, access_before)?, raw_before_access);
        let (after_stage, after_access) =
            mask_queue(enhanced_stages(sync_after, access_after)?, raw_after_access);
        if before_stage == VK_PIPELINE_STAGE_2_NONE || after_stage == VK_PIPELINE_STAGE_2_NONE {
            return None;
        }
        src_stage |= before_stage;
        src_access |= before_access;
        dst_stage |= after_stage;
        dst_access |= after_access;
    }

    // Pure read-only sources (WAR / RAR) dirty no cache: drop `src_access` and L2-coherent destination accesses so RADV emits only the execution dependency;
    // keep non-through-L2 destinations (indirect, index, transfer) so deferred GL2 writebacks still flush.
    if !had_no_access_before && src_access != VK_ACCESS_2_NONE && (src_access & write_access_bits()) == 0 {
        src_access = VK_ACCESS_2_NONE;
        dst_access &= !THROUGH_L2_ACCESS;
    }

    Some((src_stage, src_access, dst_stage, dst_access))
}

pub(crate) const MOST_READ: u32 = 4096;

#[cfg(test)]
mod tests {
    use super::*;

    const SHADING: VkPipelineStageFlags2 = PRE_RASTERIZATION | VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT;
    const UAV: VkAccessFlags2 = VK_ACCESS_2_SHADER_READ_BIT | VK_ACCESS_2_SHADER_WRITE_BIT;

    #[test]
    fn texture_barrier_offsets_fit_64_bytes() {
        let mut raw = [0u8; TEXTURE_BARRIER_BYTES];
        for (i, w) in raw.chunks_mut(4).enumerate() {
            w.copy_from_slice(&(i as u32 + 100).to_le_bytes());
        }
        let word = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
        assert_eq!((word(16), word(20)), (104, 105));
        assert_eq!(word(TEXTURE_BARRIER_FLAGS), 114);
        assert_eq!(TEXTURE_BARRIER_RESOURCE, 24);
        const { assert!(TEXTURE_BARRIER_FLAGS + 4 <= TEXTURE_BARRIER_BYTES); }
    }

    #[test]
    fn barrier_subresources_follow_the_d3d12_range() {
        assert_eq!(TEXTURE_BARRIER_SUBRESOURCES + 24, TEXTURE_BARRIER_FLAGS);
        assert_eq!(barrier_subresources([ALL_SUBRESOURCES, 0, 0, 0, 0, 0], 1, 1), Some((0, 1, 0, 1)));
        assert_eq!(barrier_subresources([ALL_SUBRESOURCES, 0, 7, 0, 3, 0], 5, 6), Some((0, 5, 0, 6)));
        assert_eq!(barrier_subresources([0, 0, 9, 9, 9, 9], 5, 6), Some((0, 1, 0, 1)));
        assert_eq!(barrier_subresources([13, 0, 0, 0, 0, 0], 5, 6), Some((3, 1, 2, 1)));
        assert_eq!(barrier_subresources([29, 0, 0, 0, 0, 0], 5, 6), Some((4, 1, 5, 1)));
        assert_eq!(barrier_subresources([30, 0, 0, 0, 0, 0], 5, 6), None, "plane 1 of a colour image");
        assert_eq!(barrier_subresources([1, 2, 3, 2, 0, 1], 5, 6), Some((1, 2, 3, 2)));
        assert_eq!(barrier_subresources([2, ALL_SUBRESOURCES, 4, ALL_SUBRESOURCES, 0, 1], 5, 6), Some((2, 3, 4, 2)));
        assert_eq!(barrier_subresources([0, 9, 0, 9, 0, 1], 1, 1), Some((0, 1, 0, 1)));
        assert_eq!(barrier_subresources([5, 1, 0, 1, 0, 1], 5, 6), None, "first mip past the image");
        assert_eq!(barrier_subresources([0, 1, 6, 1, 0, 1], 5, 6), None, "first slice past the image");
        assert_eq!(barrier_subresources([0, 1, 0, 0, 0, 1], 5, 6), Some((0, 1, 0, 1)), "NumArraySlices 0: one slice");
        assert_eq!(barrier_subresources([1, 2, 5, 0, 0, 1], 5, 6), Some((1, 2, 5, 1)), "NumArraySlices 0 at the last slice");
        assert_eq!(barrier_subresources([0, 1, 6, 0, 0, 1], 5, 6), None, "NumArraySlices 0 past the image");
        assert_eq!(barrier_subresources([0, 1, 0, 1, 1, 1], 5, 6), None, "plane 1 of a colour image");
        assert_eq!(barrier_subresources([0, 1, 0, 1, 0, 0], 5, 6), None, "no planes");
        assert_eq!(barrier_subresources([ALL_SUBRESOURCES, 0, 0, 0, 0, 0], 0, 1), None, "an image with no mips");
    }

    #[test]
    fn shader_scopes_make_the_dependency_they_name() {
        assert_eq!(
            enhanced_dependency(&[[2, 0x1000, 0x1000, 0x10, 0x10, 0, 0]], QueueKind::Graphics),
            Some((SHADING, UAV, SHADING, UAV))
        );
        assert_eq!(
            enhanced_dependency(&[[1, 0x80, 0x10, 0x10, 0x80, 3, 6]], QueueKind::Graphics),
            Some((
                VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                UAV,
                VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
                VK_ACCESS_2_SHADER_READ_BIT
            ))
        );
        let two = enhanced_dependency(
            &[[2, 0x80, 0x80, 0x10, 0x10, 0, 0], [0, 0x8, 0x10, 0x10, 0x2, 0, 0]],
            QueueKind::Graphics,
        )
        .unwrap();
        assert_eq!(two.0, VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT | PRE_RASTERIZATION);
        assert_eq!(two.3, UAV | VK_ACCESS_2_UNIFORM_READ_BIT);
    }

    #[test]
    fn uav_pre_clear_masks_order_shader_and_transfer_before_clear() {
        let (ss, sa, ds, da) = uav_pre_clear_masks(QueueKind::Graphics);
        assert_eq!(
            ss,
            VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT
                | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT
                | VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT
        );
        assert_ne!(sa & VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT, 0);
        assert_eq!(ds, VK_PIPELINE_STAGE_2_CLEAR_BIT | VK_PIPELINE_STAGE_2_COPY_BIT);
        assert_eq!(da, VK_ACCESS_2_TRANSFER_WRITE_BIT);

        let (ss, _, ds, da) = uav_pre_clear_masks(QueueKind::Compute);
        assert_eq!(ss, VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT);
        assert_eq!(ds, VK_PIPELINE_STAGE_2_CLEAR_BIT | VK_PIPELINE_STAGE_2_COPY_BIT);
        assert_eq!(da, VK_ACCESS_2_TRANSFER_WRITE_BIT);
    }

    #[test]
    fn a_compute_list_keeps_its_compute_stages() {
        let c = VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT;
        assert_eq!(
            enhanced_dependency(&[[2, 0x1000, 0x1000, 0x10, 0x10, 0, 0]], QueueKind::Compute),
            Some((c, UAV, c, UAV))
        );
        assert_eq!(
            enhanced_dependency(&[[2, 0x10, 0x80, 0x80, 0x10, 0, 0]], QueueKind::Compute),
            None,
            "pixel shading on a compute list: no stage for its access"
        );
        assert_eq!(
            enhanced_dependency(&[[2, 0x80, 0x10, 0x10, 0x80, 0, 0]], QueueKind::Compute),
            None,
            "a later scope left with no stage"
        );
    }

    #[test]
    fn vertex_shading_names_the_pre_rasterization_stages_alone() {
        let (src, _, dst, _) =
            enhanced_dependency(&[[2, 0x8, 0x8, 0x10, 0x10, 0, 0]], QueueKind::Graphics).unwrap();
        assert_eq!((src, dst), (PRE_RASTERIZATION, PRE_RASTERIZATION));
        let (_, _, dst, da) =
            enhanced_dependency(&[[0, 0x8, 0x8, 0x10, 0x1, 0, 0]], QueueKind::Graphics).unwrap();
        assert_eq!(dst, PRE_RASTERIZATION | VK_PIPELINE_STAGE_2_VERTEX_ATTRIBUTE_INPUT_BIT);
        assert_eq!(da, VK_ACCESS_2_VERTEX_ATTRIBUTE_READ_BIT);
    }

    #[test]
    fn non_shader_enhanced_scopes_translate_precisely() {
        assert_eq!(
            enhanced_dependency(&[[2, 0x1000, 0x800, 0x10, 0x200, 0, 0]], QueueKind::Graphics),
            Some((
                SHADING,
                UAV,
                VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
                VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT
            ))
        );
        assert_eq!(
            enhanced_dependency(&[[1, 0x40, 0x1000, 0x8, 0x80, 2, 6]], QueueKind::Graphics),
            Some((
                VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
                SHADING,
                VK_ACCESS_2_SHADER_READ_BIT
            ))
        );
        assert_eq!(
            enhanced_dependency(&[[1, 0x1000, 0x200, 0x10, 0x800, 3, 7]], QueueKind::Graphics),
            Some((
                SHADING,
                UAV,
                VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                VK_ACCESS_2_TRANSFER_READ_BIT
            ))
        );
        assert_eq!(
            enhanced_dependency(&[[1, 0x20, 0x1000, 0x20, 0x80, 4, 6]], QueueKind::Graphics),
            Some((
                VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
                    | VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT,
                VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT
                    | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT,
                SHADING,
                VK_ACCESS_2_SHADER_READ_BIT
            ))
        );
    }

    #[test]
    fn read_only_src_access_drops_through_l2_dst_access_but_keeps_non_l2_clients() {
        assert_eq!(
            enhanced_dependency(&[[1, 0x1000, 0x1000, 0x80, 0x10, 6, 3]], QueueKind::Graphics),
            Some((SHADING, VK_ACCESS_2_NONE, SHADING, VK_ACCESS_2_NONE))
        );
        assert_eq!(
            enhanced_dependency(&[[1, 0x1000, 0x40, 0x80, 0x8, 6, 2]], QueueKind::Graphics),
            Some((
                SHADING,
                VK_ACCESS_2_NONE,
                VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                VK_ACCESS_2_NONE
            ))
        );
        assert_eq!(
            enhanced_dependency(&[[2, 0x1000, 0x800, 0x80, 0x200, 0, 0]], QueueKind::Graphics),
            Some((
                SHADING,
                VK_ACCESS_2_NONE,
                VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
                VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT
            ))
        );
    }

    #[test]
    fn a_none_scope_keeps_the_full_barrier() {
        // D3D12 leaves what a NONE scope does not order to the ExecuteCommandLists boundary, and our submissions do not wait on each other.
        assert_eq!(enhanced_dependency(&[[1, 0, 0x1000, 0x8000_0000, 0x10, 0xffff_ffff, 3]], QueueKind::Graphics), None, "first use: SyncBefore NONE");
        assert_eq!(enhanced_dependency(&[[1, 0x1000, 0, 0x80, 0x8000_0000, 6, 0xffff_ffff]], QueueKind::Graphics), None, "last use: SyncAfter NONE");
        assert_eq!(enhanced_dependency(&[[1, 0, 0, 0x8000_0000, 0x8000_0000, 0, 0]], QueueKind::Graphics), None, "nothing at all");
        assert_eq!(
            enhanced_dependency(&[[1, 0x1000, 0x1000, 0x80, 0x10, 6, 3], [1, 0, 0x1000, 0x8000_0000, 0x10, 0xffff_ffff, 3]], QueueKind::Graphics),
            None,
            "a NONE scope after a precise barrier of the group"
        );
        assert_eq!(enhanced_dependency(&[[1, 0, 0x80, 0x8000_0000, 0x10, 0xffff_ffff, 3]], QueueKind::Compute), None, "compute list: SyncBefore NONE");
        assert_eq!(enhanced_dependency(&[[2, 0x8, 0x80, 0x8000_0000, 0x10, 0, 0]], QueueKind::Compute), None, "compute list: a before scope with no compute stage");
        assert_eq!(enhanced_dependency(&[[2, 0, 0x1000, 0x10, 0x10, 0, 0]], QueueKind::Graphics), None, "an access before with no stage before");
        assert_eq!(enhanced_dependency(&[[2, 0x1000, 0, 0x10, 0x10, 0, 0]], QueueKind::Graphics), None, "an access after with no stage after");
    }

    #[test]
    fn unmodeled_scopes_stay_on_the_full_barrier() {
        for (words, why) in [
            ([2, 0x1000, 0x1000, 0, 0x10, 0, 0], "COMMON access"),
            ([2, 0x1, 0x1000, 0x10, 0x10, 0, 0], "SYNC_ALL"),
            ([3, 0x1000, 0x1000, 0x10, 0x10, 0, 0], "a group type we do not know"),
            ([2, 0x8000_1000, 0x1000, 0x10, 0x10, 0, 0], "a split barrier"),
            ([2, 0x100, 0x1000, 0x10, 0x10, 0, 0], "raytracing sync"),
        ] {
            assert_eq!(
                enhanced_dependency(&[[2, 0x1000, 0x1000, 0x10, 0x10, 0, 0], words], QueueKind::Graphics),
                None,
                "{why}"
            );
        }
    }

    #[test]
    fn dirty_stages_prunes_already_drained_stages_and_preserves_non_l2_acquires() {
        let mut d = DirtyStages::ALL;
        let first = d.prune_and_update(SHADING, UAV, SHADING, UAV).unwrap();
        assert_eq!(first, (SHADING, UAV, SHADING, UAV));
        d.mark(DirtyStages::COMPUTE);
        let second = d.prune_and_update(SHADING, UAV, SHADING, UAV).unwrap();
        assert_eq!(
            second,
            (VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT, UAV, SHADING, UAV)
        );
        assert_eq!(
            d.prune_and_update(SHADING, VK_ACCESS_2_NONE, SHADING, VK_ACCESS_2_NONE),
            None
        );
        let ind = d
            .prune_and_update(
                SHADING,
                UAV,
                VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
                VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT,
            )
            .unwrap();
        assert_eq!(
            ind,
            (
                VK_PIPELINE_STAGE_2_NONE,
                VK_ACCESS_2_NONE,
                VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
                VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT
            )
        );
    }

    #[test]
    fn dirty_stages_keeps_write_bits_across_war_and_image_barriers() {
        let mut d = DirtyStages::NONE;
        d.mark(DirtyStages::COMPUTE);
        let war = d
            .prune_and_update(SHADING, VK_ACCESS_2_NONE, SHADING, VK_ACCESS_2_NONE)
            .unwrap();
        assert_eq!(
            war,
            (
                VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                VK_ACCESS_2_NONE,
                SHADING,
                VK_ACCESS_2_NONE
            )
        );
        assert_eq!(
            d.prune_and_update(SHADING, VK_ACCESS_2_NONE, SHADING, VK_ACCESS_2_NONE),
            None
        );
        // A buffer UAV -> ExecuteIndirect after this must still emit COMPUTE + UAV so RADV sets `l2_wb_pending` and flushes GL2 before CP PFP reads.
        let ind = d
            .prune_and_update(
                SHADING,
                UAV,
                VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
                VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT,
            )
            .unwrap();
        assert_eq!(
            ind,
            (
                VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                UAV,
                VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
                VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT
            )
        );

        let mut d = DirtyStages::NONE;
        d.mark(DirtyStages::GFX_SHADERS);
        let (img_ss, _, _, _) = d
            .prune_image(SHADING, UAV, SHADING, VK_ACCESS_2_SHADER_READ_BIT)
            .unwrap();
        assert_eq!(
            img_ss,
            PRE_RASTERIZATION | VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT
        );
        d.update_after_image_emit(img_ss);
        d.mark(DirtyStages::COMPUTE);
        let (img_ss2, _, _, _) = d
            .prune_image(SHADING, UAV, SHADING, VK_ACCESS_2_SHADER_READ_BIT)
            .unwrap();
        assert_eq!(img_ss2, VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT);
        d.update_after_image_emit(img_ss2);
        let ind = d
            .prune_and_update(
                SHADING,
                UAV,
                VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
                VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT,
            )
            .unwrap();
        assert_eq!(
            ind,
            (
                VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                UAV,
                VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
                VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT
            )
        );
    }

    #[test]
    fn texture_image_barrier_eligibility_guards_radv_meta_and_att_paths() {
        let depth_aspect = crate::d3d12x::backend::VK_IMAGE_ASPECT_DEPTH_BIT;
        assert!(texture_image_barrier_eligible(
            VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
            VK_ACCESS_2_SHADER_READ_BIT,
            VK_IMAGE_ASPECT_COLOR_BIT,
            false,
        ));
        assert!(texture_image_barrier_eligible(
            VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT
                | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT,
            VK_ACCESS_2_SHADER_READ_BIT,
            depth_aspect,
            false,
        ));
        assert!(texture_image_barrier_eligible(
            UAV,
            VK_ACCESS_2_SHADER_READ_BIT,
            VK_IMAGE_ASPECT_COLOR_BIT,
            true,
        ));
        assert!(texture_image_barrier_eligible(
            VK_ACCESS_2_NONE,
            VK_ACCESS_2_SHADER_READ_BIT,
            VK_IMAGE_ASPECT_COLOR_BIT,
            false,
        ));
        assert!(!texture_image_barrier_eligible(
            UAV,
            VK_ACCESS_2_SHADER_READ_BIT,
            VK_IMAGE_ASPECT_COLOR_BIT,
            false,
        ));
        assert!(!texture_image_barrier_eligible(
            UAV,
            VK_ACCESS_2_SHADER_READ_BIT,
            depth_aspect,
            true,
        ));
        assert!(!texture_image_barrier_eligible(
            UAV,
            VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
            VK_IMAGE_ASPECT_COLOR_BIT,
            true,
        ));
    }

    #[test]
    fn uav_resource_barrier_uses_uav_scope_not_common() {
        let uav = D3d12ResourceBarrier {
            ty: 2,
            flags: 0,
            transition: D3d12TransitionBarrier {
                resource: std::ptr::null_mut(),
                subresource: 0,
                state_before: 0,
                state_after: 0,
            },
        };
        let (ss, sa, ds, da) = collect_resource_barriers(QueueKind::Graphics, &[uav]);
        assert_eq!(ss, VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT);
        assert_eq!(sa, VK_ACCESS_2_SHADER_STORAGE_READ_BIT | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT);
        assert_eq!(ds, ss);
        assert_eq!(da, sa);
    }

    fn transition(before: u32, after: u32) -> D3d12ResourceBarrier {
        D3d12ResourceBarrier {
            ty: 0,
            flags: 0,
            transition: D3d12TransitionBarrier {
                resource: std::ptr::null_mut(),
                subresource: 0,
                state_before: before,
                state_after: after,
            },
        }
    }

    #[test]
    fn uav_clear_barrier_covers_clear_and_copy_to_shader_and_transfer() {
        let (src_stage, src_access, dst_stage, dst_access) = uav_clear_masks(QueueKind::Graphics);
        assert_eq!(src_stage, VK_PIPELINE_STAGE_2_CLEAR_BIT | VK_PIPELINE_STAGE_2_COPY_BIT);
        assert_eq!(src_access, VK_ACCESS_2_TRANSFER_WRITE_BIT);
        assert_eq!(
            dst_stage,
            VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT
                | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT
                | VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT
        );
        assert_eq!(
            dst_access,
            VK_ACCESS_2_SHADER_STORAGE_READ_BIT
                | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT
                | VK_ACCESS_2_TRANSFER_READ_BIT
                | VK_ACCESS_2_TRANSFER_WRITE_BIT
        );
    }

    #[test]
    fn uav_clear_masks_are_filtered_by_queue_kind() {
        let (src_stage, src_access, dst_stage, dst_access) = uav_clear_masks(QueueKind::Compute);
        assert_eq!(src_stage, VK_PIPELINE_STAGE_2_CLEAR_BIT | VK_PIPELINE_STAGE_2_COPY_BIT);
        assert_eq!(src_access, VK_ACCESS_2_TRANSFER_WRITE_BIT);
        assert_eq!(
            dst_stage,
            VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT
        );
        assert_eq!(dst_stage & VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT, 0);
        assert_eq!(
            dst_access,
            VK_ACCESS_2_SHADER_STORAGE_READ_BIT
                | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT
                | VK_ACCESS_2_TRANSFER_READ_BIT
                | VK_ACCESS_2_TRANSFER_WRITE_BIT
        );

        let (src_stage, src_access, dst_stage, dst_access) = uav_clear_masks(QueueKind::Transfer);
        assert_eq!(src_stage, VK_PIPELINE_STAGE_2_CLEAR_BIT | VK_PIPELINE_STAGE_2_COPY_BIT);
        assert_eq!(src_access, VK_ACCESS_2_TRANSFER_WRITE_BIT);
        assert_eq!(dst_stage, VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT);
        assert_eq!(
            dst_stage & (VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT),
            0
        );
        assert_eq!(
            dst_access,
            VK_ACCESS_2_TRANSFER_READ_BIT
                | VK_ACCESS_2_TRANSFER_WRITE_BIT
                | VK_ACCESS_2_MEMORY_READ_BIT
        );
    }

    #[test]
    fn direct_queue_keeps_all_stages_and_accesses() {
        let (ss, sa, ds, da) = collect_resource_barriers(
            QueueKind::Graphics,
            &[transition(STATE_UNORDERED_ACCESS, STATE_RENDER_TARGET)],
        );
        assert_eq!(ss, VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT);
        assert_eq!(sa, VK_ACCESS_2_SHADER_STORAGE_READ_BIT | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT);
        assert_eq!(ds, VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT);
        assert_eq!(da, VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT);
    }

    #[test]
    fn compute_queue_masks_graphics_stages_from_uav_and_srv() {
        let (ss, sa, ds, da) = collect_resource_barriers(
            QueueKind::Compute,
            &[transition(STATE_UNORDERED_ACCESS, STATE_NON_PIXEL_SHADER_RESOURCE)],
        );
        assert_eq!(ss, VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT);
        assert_eq!(ss & VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT, 0);
        assert_eq!(sa, VK_ACCESS_2_SHADER_STORAGE_READ_BIT | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT);
        assert_eq!(ds, VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT);
        assert_eq!(ds & VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT, 0);
        assert_eq!(da, VK_ACCESS_2_SHADER_SAMPLED_READ_BIT | VK_ACCESS_2_SHADER_READ_BIT);
    }

    #[test]
    fn compute_queue_widens_stripped_states_and_accesses_to_preserve_dependencies() {
        for state in [STATE_RENDER_TARGET, STATE_DEPTH_WRITE] {
            let (stage, access, _) = state_to_vk(state);
            assert_eq!(
                mask_for_queue(QueueKind::Compute, stage, access, VK_ACCESS_2_MEMORY_WRITE_BIT),
                (VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_MEMORY_WRITE_BIT),
                "src write state {state:#x} should widen to ALL_COMMANDS + MEMORY_WRITE on compute queue"
            );
            assert_eq!(
                mask_for_queue(QueueKind::Compute, stage, access, VK_ACCESS_2_MEMORY_READ_BIT),
                (VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_MEMORY_READ_BIT),
                "dst state {state:#x} should widen to ALL_COMMANDS + MEMORY_READ on compute queue"
            );
        }

        for state in [STATE_DEPTH_READ, STATE_INDEX_BUFFER] {
            let (stage, access, _) = state_to_vk(state);
            assert_eq!(
                mask_for_queue(QueueKind::Compute, stage, access, VK_ACCESS_2_MEMORY_WRITE_BIT),
                (VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_NONE),
                "src read-only state {state:#x} should widen to ALL_COMMANDS without MEMORY_WRITE"
            );
            assert_eq!(
                mask_for_queue(QueueKind::Compute, stage, access, VK_ACCESS_2_MEMORY_READ_BIT),
                (VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_MEMORY_READ_BIT),
                "dst state {state:#x} should widen to ALL_COMMANDS + MEMORY_READ on compute queue"
            );
        }

        let (stage, access, _) = state_to_vk(STATE_PIXEL_SHADER_RESOURCE);
        assert_eq!(
            mask_for_queue(QueueKind::Compute, stage, access, VK_ACCESS_2_MEMORY_WRITE_BIT),
            (
                VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                VK_ACCESS_2_SHADER_SAMPLED_READ_BIT | VK_ACCESS_2_SHADER_READ_BIT,
            )
        );
        assert_eq!(
            mask_for_queue(QueueKind::Compute, stage, access, VK_ACCESS_2_MEMORY_READ_BIT),
            (
                VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                VK_ACCESS_2_SHADER_SAMPLED_READ_BIT
                    | VK_ACCESS_2_SHADER_READ_BIT
                    | VK_ACCESS_2_MEMORY_READ_BIT,
            )
        );

        let (stage, access, _) = state_to_vk(STATE_RESOLVE_DEST);
        assert_eq!(
            mask_for_queue(QueueKind::Compute, stage, access, VK_ACCESS_2_MEMORY_WRITE_BIT),
            (VK_PIPELINE_STAGE_2_RESOLVE_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT)
        );

        let (stage, access, _) = state_to_vk(STATE_VERTEX_AND_CBV);
        assert_eq!(
            mask_for_queue(QueueKind::Compute, stage, access, VK_ACCESS_2_MEMORY_WRITE_BIT),
            (VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_UNIFORM_READ_BIT)
        );
        assert_eq!(
            mask_for_queue(QueueKind::Compute, stage, access, VK_ACCESS_2_MEMORY_READ_BIT),
            (
                VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                VK_ACCESS_2_UNIFORM_READ_BIT | VK_ACCESS_2_MEMORY_READ_BIT,
            )
        );
    }

    #[test]
    fn copy_queue_preserves_transfer_and_widens_stripped_dependencies() {
        let (ss, sa, ds, da) = collect_resource_barriers(
            QueueKind::Transfer,
            &[transition(STATE_COPY_DEST, STATE_COPY_SOURCE)],
        );
        assert_eq!(ss, VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT);
        assert_eq!(sa, VK_ACCESS_2_TRANSFER_WRITE_BIT);
        assert_eq!(ds, VK_PIPELINE_STAGE_2_COPY_BIT);
        assert_eq!(da, VK_ACCESS_2_TRANSFER_READ_BIT);

        let (ss, sa, ds, da) = collect_resource_barriers(
            QueueKind::Transfer,
            &[transition(STATE_UNORDERED_ACCESS, STATE_COMMON)],
        );
        assert_eq!(ss, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT);
        assert_eq!(sa, VK_ACCESS_2_MEMORY_WRITE_BIT);
        assert_eq!(ds, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT);
        assert_eq!(da, VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT);

        for src_state in [
            STATE_INDIRECT_ARGUMENT,
            STATE_NON_PIXEL_SHADER_RESOURCE,
            STATE_PIXEL_SHADER_RESOURCE,
        ] {
            let (ss, sa, ds, da) = collect_resource_barriers(
                QueueKind::Transfer,
                &[transition(src_state, STATE_RT_ACCELERATION_STRUCTURE)],
            );
            assert_eq!(
                (ss, sa, ds, da),
                (
                    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    VK_ACCESS_2_NONE,
                    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    VK_ACCESS_2_MEMORY_READ_BIT,
                ),
                "read-only src state {src_state:#x} should not add MEMORY_WRITE on transfer queue"
            );
        }
    }

    #[test]
    fn paused_pass_orders_attachment_writes_against_reopened_loads() {
        let base =
            enhanced_dependency(&[[2, 0x1000, 0x1000, 0x10, 0x10, 0, 0]], QueueKind::Graphics)
                .unwrap();
        assert_eq!(with_paused_pass(base.0, base.1, base.2, base.3, false, false), base);
        let (ss, sa, ds, da) = with_paused_pass(base.0, base.1, base.2, base.3, true, true);
        let att_stages = VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT
            | VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
            | VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT;
        assert_eq!(ss & att_stages, att_stages);
        assert_eq!(ds & att_stages, att_stages);
        assert_ne!(sa & VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT, 0);
        assert_ne!(sa & VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT, 0);
        assert_ne!(da & VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT, 0);
        assert_ne!(da & VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT, 0);
        let (ss_c, sa_c, _, _) = with_paused_pass(base.0, base.1, base.2, base.3, true, false);
        assert_ne!(ss_c & VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT, 0);
        assert_eq!(ss_c & VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT, 0);
        assert_eq!(sa_c & VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT, 0);
    }

    #[test]
    fn acceleration_structure_barrier_bits_are_gated_on_host_rt() {
        let as_rw = VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR
            | VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR;

        let (rt_s_off, rt_a_off, _) = state_to_vk_for(STATE_RT_ACCELERATION_STRUCTURE, false);
        assert_eq!(rt_s_off & VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR, 0);
        assert_eq!(rt_a_off & as_rw, 0);
        let (uav_s_off, uav_a_off, _) = uav_state_for(false);
        assert_eq!(uav_s_off & VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR, 0);
        assert_eq!(uav_a_off & as_rw, 0);
        let (np_s_off, _, _) = state_to_vk_for(STATE_NON_PIXEL_SHADER_RESOURCE, false);
        assert_eq!(np_s_off & VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR, 0);
        assert_eq!(compute_access_for(false) & as_rw, 0);
        assert_eq!(write_access_bits_for(false) & as_rw, 0);

        let (rt_s_on, rt_a_on, _) = state_to_vk_for(STATE_RT_ACCELERATION_STRUCTURE, true);
        assert_ne!(rt_s_on & VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR, 0);
        assert_eq!(rt_a_on & as_rw, as_rw);
        let (uav_s_on, uav_a_on, _) = uav_state_for(true);
        assert_ne!(uav_s_on & VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR, 0);
        assert_eq!(uav_a_on & as_rw, as_rw);
        let (np_s_on, np_a_on, _) = state_to_vk_for(STATE_NON_PIXEL_SHADER_RESOURCE, true);
        assert_ne!(np_s_on & VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR, 0);
        assert_ne!(np_a_on & VK_ACCESS_2_SHADER_READ_BIT, 0);
        assert_eq!(compute_access_for(true) & as_rw, as_rw);
        assert_ne!(
            write_access_bits_for(true) & VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR,
            0
        );
    }
}
