use std::sync::Arc;
use pengvin_probe::Mutex;

use crate::vk::ffi::*;
use crate::vk::{VkBufferAlloc, VkContext};
use pengvin_shader::indexed_abi::{BINDING_TOP_LEVELS, TOP_LEVEL_ROWS, TOP_LEVEL_STRUCTURES};

pub(crate) const KEYS_BYTES: u64 = TOP_LEVEL_ROWS as u64 * 8;

pub(crate) struct TopLevelRows {
    ctx: &'static VkContext,
    set: VkDescriptorSet,
    keys: VkBuffer,
}

impl TopLevelRows {
    pub(super) fn new(ctx: &'static VkContext, set: VkDescriptorSet, keys: &VkBufferAlloc) -> Self {
        Self { ctx, set, keys: keys.buffer }
    }

    /// The keys' buffer, which only a command recorded in the stream may write once a list that
    /// reads it can be in flight.
    pub(crate) fn keys(&self) -> VkBuffer {
        self.keys
    }

    /// The array is `UPDATE_AFTER_BIND` and partly bound, so this writes at once from the host: the caller writes only an element no list in flight can read (retire lag, `pool::Retirement`).
    pub(crate) fn write_structure(&self, element: u32, structure: VkAccelerationStructureKHR) {
        debug_assert!(element < TOP_LEVEL_STRUCTURES);
        let structures = [structure];
        let info = VkWriteDescriptorSetAccelerationStructureKHR {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET_ACCELERATION_STRUCTURE_KHR,
            pNext: std::ptr::null(),
            accelerationStructureCount: 1,
            pAccelerationStructures: structures.as_ptr(),
        };
        let write = VkWriteDescriptorSet {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            pNext: (&raw const info).cast(),
            dstSet: self.set,
            dstBinding: BINDING_TOP_LEVELS,
            dstArrayElement: element,
            descriptorCount: 1,
            descriptorType: VK_DESCRIPTOR_TYPE_ACCELERATION_STRUCTURE_KHR,
            pImageInfo: std::ptr::null(),
            pBufferInfo: std::ptr::null(),
            pTexelBufferView: std::ptr::null(),
        };
        unsafe {
            (self.ctx.dev.update_descriptor_sets)(self.ctx.device, 1, &write, 0, std::ptr::null());
        }
    }
}

/// Never cleared: once set 0 is made nothing made for it is destroyed (see `indexed`).
static CURRENT: Mutex<Option<Arc<TopLevelRows>>> = Mutex::new(None);

pub(super) fn made(rows: Arc<TopLevelRows>) {
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(rows);
}

pub(crate) fn current() -> Option<Arc<TopLevelRows>> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
