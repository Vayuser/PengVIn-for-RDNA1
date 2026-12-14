use super::*;
use pengvin_shader::spirv::indexed_abi::{BINDING_GLOBALS, RuntimeGlobals};

#[derive(Clone, Copy)]
pub(super) struct Regions {
    pub nodes: u64,
    pub rays: u64,
    pub out: u64,
}

pub(super) const FIXED: Regions = Regions {
    nodes: NODES,
    rays: RAYS,
    out: OUT,
};
// Offset zero is the shader's fallback for an out-of-window access.
pub(super) const COMPACT: Regions = Regions {
    nodes: PAGE as u64,
    rays: (PAGE + BYTES) as u64,
    out: (PAGE + 2 * BYTES) as u64,
};

pub(super) struct Memory(Option<Rebased>);

// Holds what `new` has made so far, so that dropping it after a failed step frees exactly that.
struct Rebased {
    ctx: &'static VkContext,
    arena: Option<VkBufferAlloc>,
    mapped: *mut u8,
    globals: Option<VkBufferAlloc>,
    layout: VkDescriptorSetLayout,
    pool: VkDescriptorPool,
    set: VkDescriptorSet,
}

impl Memory {
    pub fn new(ctx: &'static VkContext, rebased: bool) -> (Self, Runner) {
        if rebased {
            let storage = Rebased::new(ctx).expect("the rebased ray arena");
            let runner =
                Runner::with_set_layouts(ctx, &[storage.layout]).expect("indexed compute layout");
            (Self(Some(storage)), runner)
        } else {
            let runner = Runner::new(ctx).expect("harness runner");
            runner.declare((4 << 20, 1 << 37)).expect(
                "the driver maps memory at chosen addresses (VK_DRIVER_FILES of the patched Mesa)",
            );
            runner
                .place(&[
                    (NODES, scene()),
                    (RAYS, vec![0; BYTES]),
                    (OUT, vec![0; BYTES]),
                ])
                .expect("the nodes at their address");
            (Self(None), runner)
        }
    }

    pub fn regions(&self) -> Regions {
        if self.0.is_some() { COMPACT } else { FIXED }
    }

    fn mapped(&self, addr: u64) -> *mut u8 {
        match &self.0 {
            Some(storage) => unsafe { storage.mapped.add(addr as usize) },
            None => addr as *mut u8,
        }
    }

    pub fn read(&self, addr: u64, out: &mut [u8]) -> bool {
        let r = self.regions();
        let inside = [r.nodes, r.rays, r.out].iter().any(|&base| {
            addr >= base
                && addr
                    .checked_add(out.len() as u64)
                    .is_some_and(|end| end <= base + BYTES as u64)
        });
        if inside {
            unsafe {
                std::ptr::copy_nonoverlapping(self.mapped(addr), out.as_mut_ptr(), out.len())
            };
        }
        inside
    }

    pub fn input(&mut self) -> &mut [u32; 64 * 16] {
        unsafe { &mut *self.mapped(self.regions().rays).cast() }
    }

    pub fn output(&mut self) -> &mut [u32; 64 * 8] {
        unsafe { &mut *self.mapped(self.regions().out).cast() }
    }

    pub fn dispatch(&self, runner: &Runner, pipeline: VkPipeline, push: &[u32; 64]) {
        match &self.0 {
            Some(storage) => runner.dispatch_title_readback(pipeline, push, [1, 1, 1], storage.set),
            None => runner.dispatch_title(pipeline, push, [1, 1, 1]),
        }
        .expect("the dispatch");
    }
}

impl Rebased {
    fn new(ctx: &'static VkContext) -> Result<Self, VkError> {
        let mut storage = Self {
            ctx,
            arena: None,
            mapped: std::ptr::null_mut(),
            globals: None,
            layout: VK_NULL_HANDLE,
            pool: VK_NULL_HANDLE,
            set: VK_NULL_HANDLE,
        };
        let size = COMPACT.out + BYTES as u64;
        let coherent = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        let arena = storage.arena.insert(ctx.create_buffer(
            size,
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            coherent,
            true,
        )?);
        storage.mapped = arena.mapped;
        let globals = storage.globals.insert(ctx.create_buffer(
            size_of::<RuntimeGlobals>() as u64,
            VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT,
            coherent,
            false,
        )?);
        let nodes = scene();
        unsafe {
            arena.mapped.write_bytes(0, size as usize);
            arena
                .mapped
                .add(COMPACT.nodes as usize)
                .copy_from_nonoverlapping(nodes.as_ptr(), nodes.len());
            globals
                .mapped
                .cast::<RuntimeGlobals>()
                .write(RuntimeGlobals {
                    arena_gpu_va: arena.device_address,
                    space_size: size,
                    ..RuntimeGlobals::default()
                });
        }

        let binding = VkDescriptorSetLayoutBinding {
            binding: BINDING_GLOBALS,
            descriptorType: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
            descriptorCount: 1,
            stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
            pImmutableSamplers: std::ptr::null(),
        };
        let info = VkDescriptorSetLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            bindingCount: 1,
            pBindings: &binding,
        };
        let mut layout = VK_NULL_HANDLE;
        VkError::check("vkCreateDescriptorSetLayout", unsafe {
            (ctx.dev.create_descriptor_set_layout)(ctx.device, &info, std::ptr::null(), &mut layout)
        })?;
        storage.layout = layout;
        let size = VkDescriptorPoolSize {
            r#type: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
            descriptorCount: 1,
        };
        let info = VkDescriptorPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            maxSets: 1,
            poolSizeCount: 1,
            pPoolSizes: &size,
        };
        let mut pool = VK_NULL_HANDLE;
        VkError::check("vkCreateDescriptorPool", unsafe {
            (ctx.dev.create_descriptor_pool)(ctx.device, &info, std::ptr::null(), &mut pool)
        })?;
        storage.pool = pool;
        let info = VkDescriptorSetAllocateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            descriptorPool: storage.pool,
            descriptorSetCount: 1,
            pSetLayouts: &storage.layout,
        };
        let mut set = VK_NULL_HANDLE;
        VkError::check("vkAllocateDescriptorSets", unsafe {
            (ctx.dev.allocate_descriptor_sets)(ctx.device, &info, &mut set)
        })?;
        storage.set = set;
        let buffer = VkDescriptorBufferInfo {
            buffer: globals.buffer,
            offset: 0,
            range: globals.size,
        };
        let write = VkWriteDescriptorSet {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            pNext: std::ptr::null(),
            dstSet: storage.set,
            dstBinding: BINDING_GLOBALS,
            dstArrayElement: 0,
            descriptorCount: 1,
            descriptorType: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
            pImageInfo: std::ptr::null(),
            pBufferInfo: &buffer,
            pTexelBufferView: std::ptr::null(),
        };
        unsafe { (ctx.dev.update_descriptor_sets)(ctx.device, 1, &write, 0, std::ptr::null()) };
        Ok(storage)
    }
}

impl Drop for Rebased {
    fn drop(&mut self) {
        let ctx = self.ctx;
        // Vulkan ignores a null pool or layout, what a failed `new` leaves; the pool frees its set.
        unsafe {
            (ctx.dev.destroy_descriptor_pool)(ctx.device, self.pool, std::ptr::null());
            (ctx.dev.destroy_descriptor_set_layout)(ctx.device, self.layout, std::ptr::null());
        }
        for buffer in [self.globals.take(), self.arena.take()]
            .into_iter()
            .flatten()
        {
            ctx.destroy_buffer_alloc(buffer);
        }
    }
}
