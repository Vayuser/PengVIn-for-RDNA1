use crate::d3d12x::backend::{
    self, VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT, VK_ACCESS_2_SHADER_WRITE_BIT,
    VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
    VK_STRUCTURE_TYPE_DEPENDENCY_INFO, VK_STRUCTURE_TYPE_DISPATCH_INDIRECT_2_INFO_KHR,
    VK_STRUCTURE_TYPE_DRAW_INDIRECT_2_INFO_KHR, VK_STRUCTURE_TYPE_DRAW_INDIRECT_COUNT_2_INFO_KHR,
    VK_STRUCTURE_TYPE_MEMORY_BARRIER_2, VkCommandBuffer, VkDependencyInfo, VkDeviceAddressRange,
    VkDispatchIndirect2Info, VkDrawIndirect2Info, VkDrawIndirectCount2Info, VkMemoryBarrier2,
    VkStridedDeviceAddressRange,
};
use crate::d3d12x::indirect;

#[derive(Clone, Copy)]
pub(super) enum DrawCall {
    Vertices { count: u32, instances: u32, first: u32, first_instance: u32 },
    Indexed { count: u32, instances: u32, first: u32, base_vertex: i32, first_instance: u32 },
    Mesh([u32; 3]),
    Indirect { kind: u32, range: VkStridedDeviceAddressRange, count: VkDeviceAddressRange, max: u32 },
    Dispatch([u32; 3]),
    DispatchIndirect(u64),
}

impl DrawCall {
    pub(super) fn indexed(&self) -> bool {
        match self {
            DrawCall::Indexed { .. } => true,
            DrawCall::Indirect { kind, .. } => *kind == indirect::ARG_DRAW_INDEXED,
            _ => false,
        }
    }
}

pub(super) fn emit(cmd: VkCommandBuffer, call: DrawCall) -> bool {
    issue(cmd, call)
}

/// Scoped barrier between a `ClampRecords` kernel dispatch and the indirect issue that reads
/// its output: one global `VkMemoryBarrier2` (no resource), narrowed by stage/access pair to
/// compute-shader writes becoming indirect-command reads. Never `ALL_COMMANDS` /
/// `MEMORY_READ|MEMORY_WRITE`: this orders only the clamp kernel against indirect fetch.
pub(super) fn clamp_barrier(cmd: VkCommandBuffer) {
    let Some(vk) = backend::get() else {
        return;
    };
    let barrier = VkMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
        src_access_mask: VK_ACCESS_2_SHADER_WRITE_BIT,
        dst_stage_mask: VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
        dst_access_mask: VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT,
    };
    let dep = VkDependencyInfo {
        s_type: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        p_next: std::ptr::null(),
        dependency_flags: 0,
        memory_barrier_count: 1,
        p_memory_barriers: &barrier,
        buffer_memory_barrier_count: 0,
        p_buffer_memory_barriers: std::ptr::null(),
        image_memory_barrier_count: 0,
        p_image_memory_barriers: std::ptr::null(),
    };
    // SAFETY: a barrier with no resource in it, issued into a live command buffer.
    unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
}

fn issue(cmd: VkCommandBuffer, call: DrawCall) -> bool {
    let Some(vk) = backend::get() else {
        return false;
    };
    unsafe {
        match call {
            DrawCall::Vertices { count, instances, first, first_instance } => {
                (vk.fns.cmd_draw)(cmd, count, instances, first, first_instance);
            }
            DrawCall::Indexed { count, instances, first, base_vertex, first_instance } => {
                (vk.fns.cmd_draw_indexed)(cmd, count, instances, first, base_vertex, first_instance);
            }
            DrawCall::Mesh([x, y, z]) => {
                if let Some(f) = vk.fns.cmd_draw_mesh_tasks_ext {
                    f(cmd, x, y, z);
                } else {
                    return false;
                }
            }
            DrawCall::Indirect { kind, range, count, max } => {
                let (plain, counted) = match kind {
                    indirect::ARG_DRAW => (Some(vk.fns.cmd_draw_indirect2), Some(vk.fns.cmd_draw_indirect_count2)),
                    indirect::ARG_DRAW_INDEXED => {
                        (Some(vk.fns.cmd_draw_indexed_indirect2), Some(vk.fns.cmd_draw_indexed_indirect_count2))
                    }
                    _ => (vk.fns.cmd_draw_mesh_tasks_indirect2, vk.fns.cmd_draw_mesh_tasks_indirect_count2),
                };
                crate::um::reach("indirect draw arguments", range.address, range.size);
                crate::um::reach("an indirect draw count", count.address, count.size);
                let has_count = count.address != 0;
                // `title_range` stays in title VA space so split offsets apply before conversion.
                let title_range = range;
                let range = VkStridedDeviceAddressRange { address: crate::um::to_gpu_va(range.address), ..range };
                let count = VkDeviceAddressRange { address: crate::um::to_gpu_va(count.address), ..count };
                if has_count {
                    if let Some(f) = counted {
                        let info = VkDrawIndirectCount2Info {
                            s_type: VK_STRUCTURE_TYPE_DRAW_INDIRECT_COUNT_2_INFO_KHR,
                            p_next: std::ptr::null(),
                            range,
                            flags: backend::TITLE_ADDRESS,
                            count_range: count,
                            count_flags: backend::TITLE_ADDRESS,
                            // Belt and braces: the count buffer remains the hardware cap, this
                            // only bounds a garbage count. `clamp_budget` is `max.min(BUDGET)`
                            // when clamping is enabled (the default), passthrough when off.
                            max_draw_count: indirect::clamp_budget(max),
                        };
                        f(cmd, &info);
                    } else {
                        return false;
                    }
                } else if let Some(f) = plain {
                    let is_plain_draw =
                        matches!(kind, indirect::ARG_DRAW | indirect::ARG_DRAW_INDEXED);
                    if is_plain_draw && indirect::clamp_enabled() && max > indirect::PART {
                        // Split into <= PART-record calls (at most SPLIT). A `max` past
                        // SPLIT * PART is capped there instead of over-issued: beyond that
                        // budget the CPU clamp path/kernel, not this issue, is responsible.
                        // Mesh draws never enter here (single call below, unchanged).
                        let mut parts = [(0u32, 0u32); indirect::SPLIT as usize];
                        let n = indirect::split_parts(max, &mut parts);
                        for &(offset, cnt) in &parts[..n] {
                            if cnt == 0 {
                                continue;
                            }
                            let offset_bytes = u64::from(offset) * u64::from(title_range.stride);
                            let Some(part_address) =
                                title_range.address.checked_add(offset_bytes)
                            else {
                                return false;
                            };
                            // A zero `size` is treated as unbounded (legacy callers); otherwise
                            // the part is clamped to the bytes remaining in the whole range.
                            let remaining = if title_range.size == 0 {
                                u64::MAX
                            } else {
                                title_range.size.saturating_sub(offset_bytes)
                            };
                            let part_size =
                                (u64::from(cnt) * u64::from(title_range.stride)).min(remaining);
                            if part_size == 0 {
                                continue;
                            }
                            let part_range = VkStridedDeviceAddressRange {
                                address: crate::um::to_gpu_va(part_address),
                                size: part_size,
                                stride: title_range.stride,
                            };
                            let info = VkDrawIndirect2Info {
                                s_type: VK_STRUCTURE_TYPE_DRAW_INDIRECT_2_INFO_KHR,
                                p_next: std::ptr::null(),
                                range: part_range,
                                flags: backend::TITLE_ADDRESS,
                                draw_count: cnt,
                            };
                            f(cmd, &info);
                        }
                    } else {
                        let info = VkDrawIndirect2Info {
                            s_type: VK_STRUCTURE_TYPE_DRAW_INDIRECT_2_INFO_KHR,
                            p_next: std::ptr::null(),
                            range,
                            flags: backend::TITLE_ADDRESS,
                            draw_count: max,
                        };
                        f(cmd, &info);
                    }
                } else {
                    return false;
                }
            }
            DrawCall::Dispatch([x, y, z]) => (vk.fns.cmd_dispatch)(cmd, x, y, z),
            DrawCall::DispatchIndirect(va) => {
                crate::um::reach("indirect dispatch groups", va, 12);
                let info = VkDispatchIndirect2Info {
                    s_type: VK_STRUCTURE_TYPE_DISPATCH_INDIRECT_2_INFO_KHR,
                    p_next: std::ptr::null(),
                    range: VkDeviceAddressRange { address: crate::um::to_gpu_va(va), size: 12 },
                    flags: backend::TITLE_ADDRESS,
                };
                (vk.fns.cmd_dispatch_indirect2)(cmd, &info);
            }
        }
    }
    true
}
