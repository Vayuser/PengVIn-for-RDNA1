use crate::d3d12x::backend::{
    self, VK_STRUCTURE_TYPE_DISPATCH_INDIRECT_2_INFO_KHR, VK_STRUCTURE_TYPE_DRAW_INDIRECT_2_INFO_KHR,
    VK_STRUCTURE_TYPE_DRAW_INDIRECT_COUNT_2_INFO_KHR, VkCommandBuffer, VkDeviceAddressRange, VkDispatchIndirect2Info,
    VkDrawIndirect2Info, VkDrawIndirectCount2Info, VkStridedDeviceAddressRange,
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
                            max_draw_count: max,
                        };
                        f(cmd, &info);
                    } else {
                        return false;
                    }
                } else if let Some(f) = plain {
                    let info = VkDrawIndirect2Info {
                        s_type: VK_STRUCTURE_TYPE_DRAW_INDIRECT_2_INFO_KHR,
                        p_next: std::ptr::null(),
                        range,
                        flags: backend::TITLE_ADDRESS,
                        draw_count: max,
                    };
                    f(cmd, &info);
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
