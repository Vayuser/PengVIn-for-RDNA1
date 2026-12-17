
use std::sync::Arc;
use pengvin_probe::Mutex;

use pengvin_shader::indexed_abi::{
    SDIM_1D, dxgi_numeric_class, sampled_binding, sdim_to_udim, storage_binding, view_type_to_sdim,
};

use super::card::CardViews;
use super::seam::{Gone, HandleViews};
use super::{Decoded, HandleView, decode};
use crate::d3d12x::descriptors::indexed::{ArraySlots, IndexedDescriptors};
use crate::d3d12x::descriptors::slot::publish_handle_slot;
use crate::d3d12x::host_textures::send::ShowSeam;
use crate::d3d12x::host_textures::{HostTexture, HostTextures, Retiring};
use crate::d3d12x::streamed_textures::handles::HANDLE;
use crate::d3d12x::textures::ImageViewKey;
use crate::resource::ResourceDesc;
use crate::vk::VkError;
use crate::vk::context::VkContext;
use crate::vk::ffi::*;
use crate::vk::image::{NativeImage, NativeImageDesc};
use crate::vk::retile::cmd_transition_image;

const FORMAT: u32 = 28;
const SIDE: u32 = 64;
const LEVELS: u32 = 7;

fn colour(texture: u32, level: u32) -> [u8; 4] {
    [
        (texture * 16 + level) as u8,
        level as u8 * 3,
        texture as u8 * 5,
        255,
    ]
}

const READS: u32 = 4;

#[derive(Clone, Default)]
struct Retired(Arc<Mutex<Vec<Retiring>>>);

impl Retired {
    fn drain(&self) -> Vec<u64> {
        let gone: Vec<Retiring> = std::mem::take(&mut *self.0.lock().unwrap());
        gone.iter().map(Retiring::id).collect()
    }

    fn holds(&self, id: u64) -> bool {
        self.0.lock().unwrap().iter().any(|r| r.id() == id)
    }
}

type Lingering = Arc<Mutex<Vec<Gone<CardViews>>>>;

fn resource_words() -> [u32; 14] {
    resource_words_of(3, SIDE)
}

fn resource_words_of(dimension: u32, height: u32) -> [u32; 14] {
    let desc = ResourceDesc {
        dimension,
        alignment: 0x1_0000,
        width: u64::from(SIDE),
        height,
        depth_or_array_size: 1,
        mip_levels: LEVELS as u16,
        format: FORMAT,
        sample_count: 1,
        sample_quality: 0,
        layout: 0,
        flags: 0,
    };
    let mut words = [0u32; 14];
    // SAFETY: 56 bytes of a plain description into 56 bytes.
    unsafe {
        words
            .as_mut_ptr()
            .cast::<ResourceDesc>()
            .write_unaligned(desc)
    };
    words
}

fn title_view(handle: u64, first: u32) -> HandleView {
    title_view_of(&resource_words(), 4, handle, first)
}

fn title_view_of(resource: &[u32; 14], kind: u32, handle: u64, first: u32) -> HandleView {
    let mut record = [0u32; 16];
    record[..6].copy_from_slice(&[FORMAT, kind, 0x1688, 0, first, u32::MAX]);
    record[10] = handle as u32;
    record[11] = (handle >> 32) as u32;
    match decode(resource, &record, false) {
        Decoded::Handle(view) => view,
        other => panic!("the record of a view of {handle:#x} decoded as {other:?}"),
    }
}

fn publish(
    views: &HandleViews<CardViews>,
    view: &HandleView,
    slot: &mut [u32; 8],
) -> Option<[u32; 8]> {
    let at = std::ptr::from_mut(slot) as u64;
    views.publish(view, at, |words, store| {
        publish_handle_slot(at, words, store)
    })
}

fn texture(ctx: &VkContext, host: &Arc<HostTextures>, n: u32, first: u32) -> Arc<HostTexture> {
    let full = NativeImageDesc::tex2d(FORMAT, SIDE, SIDE, LEVELS);
    texture_of(ctx, host, &full, n, first)
}

fn texture_of(
    ctx: &VkContext,
    host: &Arc<HostTextures>,
    full: &NativeImageDesc,
    n: u32,
    first: u32,
) -> Arc<HostTexture> {
    let texture = host.create(full, first).expect("a host texture");
    let image = texture.image().expect("the card makes the image");
    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        cmd_transition_image(
            ctx,
            cmd,
            image.image,
            VK_IMAGE_ASPECT_COLOR_BIT,
            VK_IMAGE_LAYOUT_UNDEFINED,
            VK_IMAGE_LAYOUT_GENERAL,
            VK_PIPELINE_STAGE_2_NONE,
            VK_ACCESS_2_NONE,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
        );
        for level in 0..LEVELS - first {
            let c = colour(n, first + level).map(|b| f32::from(b) / 255.0);
            let range = VkImageSubresourceRange {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                baseMipLevel: level,
                levelCount: 1,
                baseArrayLayer: 0,
                layerCount: 1,
            };
            // SAFETY: a live image in the general layout, a level of it.
            unsafe {
                (ctx.dev.cmd_clear_color_image)(
                    cmd,
                    image.image,
                    VK_IMAGE_LAYOUT_GENERAL,
                    &c,
                    1,
                    &range,
                );
            }
        }
        barrier(ctx, cmd);
        Ok(())
    })
    .expect("clear the levels");
    texture
}

fn barrier(ctx: &VkContext, cmd: VkCommandBuffer) {
    let barrier = VkMemoryBarrier2 {
        sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        pNext: std::ptr::null(),
        srcStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        srcAccessMask: VK_ACCESS_2_MEMORY_WRITE_BIT,
        dstStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        dstAccessMask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
    };
    let dep = VkDependencyInfo {
        sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        pNext: std::ptr::null(),
        dependencyFlags: 0,
        memoryBarrierCount: 1,
        pMemoryBarriers: &barrier,
        bufferMemoryBarrierCount: 0,
        pBufferMemoryBarriers: std::ptr::null(),
        imageMemoryBarrierCount: 0,
        pImageMemoryBarriers: std::ptr::null(),
    };
    // SAFETY: a barrier with no resource in it.
    unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
}

struct Spirv(Vec<u32>);

impl Spirv {
    fn op(&mut self, opcode: u16, operands: &[u32]) {
        self.0
            .push(((operands.len() as u32 + 1) << 16) | u32::from(opcode));
        self.0.extend_from_slice(operands);
    }
}

#[derive(Clone, Copy)]
struct Read {
    slot: u32,
    lod: u32,
}

fn program(sampled: u32, storage: u32, out: u32, reads: &[Read]) -> Vec<u32> {
    program_of(sampled, storage, out, reads, false)
}

fn program_of(sampled: u32, storage: u32, out: u32, reads: &[Read], line: bool) -> Vec<u32> {
    const CAPABILITY: u16 = 17;
    const MEMORY_MODEL: u16 = 14;
    const ENTRY_POINT: u16 = 15;
    const EXECUTION_MODE: u16 = 16;
    const DECORATE: u16 = 71;
    const TYPE_VOID: u16 = 19;
    const TYPE_INT: u16 = 21;
    const TYPE_FLOAT: u16 = 22;
    const TYPE_VECTOR: u16 = 23;
    const TYPE_IMAGE: u16 = 25;
    const TYPE_ARRAY: u16 = 28;
    const TYPE_POINTER: u16 = 32;
    const TYPE_FUNCTION: u16 = 33;
    const CONSTANT: u16 = 43;
    const CONSTANT_COMPOSITE: u16 = 44;
    const FUNCTION: u16 = 54;
    const FUNCTION_END: u16 = 56;
    const VARIABLE: u16 = 59;
    const LOAD: u16 = 61;
    const ACCESS_CHAIN: u16 = 65;
    const IMAGE_FETCH: u16 = 95;
    const IMAGE_WRITE: u16 = 99;
    const LABEL: u16 = 248;
    const RETURN: u16 = 253;
    const UNIFORM_CONSTANT: u32 = 0;

    let slots = reads.iter().map(|r| r.slot).max().unwrap_or(0) + 1;
    let mut next = 1u32;
    let mut id = || {
        next += 1;
        next - 1
    };
    let (void, func, float, int, uint, v2int, v4float) = (id(), id(), id(), id(), id(), id(), id());
    let (sampled_image, storage_image) = (id(), id());
    let (n_sampled, n_storage, sampled_array, storage_array) = (id(), id(), id(), id());
    let (p_sampled_array, p_storage_array, p_sampled, p_storage) = (id(), id(), id(), id());
    let (textures, outs, main, label, zero) = (id(), id(), id(), id(), id());
    let mut ints: Vec<(u32, u32)> = vec![(0, zero)];
    let mut int_id =
        |value: u32, id: &mut dyn FnMut() -> u32| match ints.iter().find(|(v, _)| *v == value) {
            Some(&(_, i)) => i,
            None => {
                let i = id();
                ints.push((value, i));
                i
            }
        };
    let origin = id();
    let out_slot = int_id(out, &mut id);
    let named: Vec<(u32, u32, u32)> = reads
        .iter()
        .enumerate()
        .map(|(i, r)| {
            (
                int_id(r.slot, &mut id),
                int_id(r.lod, &mut id),
                int_id(i as u32, &mut id),
            )
        })
        .collect();
    let coords: Vec<u32> = named.iter().map(|_| id()).collect();
    let body: Vec<[u32; 5]> = named
        .iter()
        .map(|_| [id(), id(), id(), id(), id()])
        .collect();

    let mut s = Spirv(vec![0x0723_0203, 0x0001_0000, 0, 0, 0]);
    s.op(CAPABILITY, &[1]);
    if line {
        s.op(CAPABILITY, &[43]);
    }
    s.op(MEMORY_MODEL, &[0, 1]);
    s.op(ENTRY_POINT, &[5, main, u32::from_le_bytes(*b"main"), 0]);
    s.op(EXECUTION_MODE, &[main, 17, 1, 1, 1]);
    for (var, binding) in [(textures, sampled), (outs, storage)] {
        s.op(DECORATE, &[var, 34, 0]);
        s.op(DECORATE, &[var, 33, binding]);
    }
    s.op(TYPE_VOID, &[void]);
    s.op(TYPE_FUNCTION, &[func, void]);
    s.op(TYPE_FLOAT, &[float, 32]);
    s.op(TYPE_INT, &[int, 32, 1]);
    s.op(TYPE_INT, &[uint, 32, 0]);
    s.op(TYPE_VECTOR, &[v2int, int, 2]);
    s.op(TYPE_VECTOR, &[v4float, float, 4]);
    s.op(TYPE_IMAGE, &[sampled_image, float, u32::from(!line), 0, 0, 0, 1, 0]);
    s.op(TYPE_IMAGE, &[storage_image, float, 1, 0, 0, 0, 2, 1]);
    s.op(CONSTANT, &[uint, n_sampled, slots]);
    s.op(CONSTANT, &[uint, n_storage, out + 1]);
    s.op(TYPE_ARRAY, &[sampled_array, sampled_image, n_sampled]);
    s.op(TYPE_ARRAY, &[storage_array, storage_image, n_storage]);
    s.op(
        TYPE_POINTER,
        &[p_sampled_array, UNIFORM_CONSTANT, sampled_array],
    );
    s.op(
        TYPE_POINTER,
        &[p_storage_array, UNIFORM_CONSTANT, storage_array],
    );
    s.op(TYPE_POINTER, &[p_sampled, UNIFORM_CONSTANT, sampled_image]);
    s.op(TYPE_POINTER, &[p_storage, UNIFORM_CONSTANT, storage_image]);
    s.op(VARIABLE, &[p_sampled_array, textures, UNIFORM_CONSTANT]);
    s.op(VARIABLE, &[p_storage_array, outs, UNIFORM_CONSTANT]);
    for &(value, i) in &ints {
        s.op(CONSTANT, &[int, i, value]);
    }
    s.op(CONSTANT_COMPOSITE, &[v2int, origin, zero, zero]);
    for (&(_, _, at), &coord) in named.iter().zip(&coords) {
        s.op(CONSTANT_COMPOSITE, &[v2int, coord, at, zero]);
    }
    s.op(FUNCTION, &[void, main, 0, func]);
    s.op(LABEL, &[label]);
    for ((&(slot, lod, _), &coord), &[p, image, texel, po, o]) in
        named.iter().zip(&coords).zip(&body)
    {
        s.op(ACCESS_CHAIN, &[p_sampled, p, textures, slot]);
        s.op(LOAD, &[sampled_image, image, p]);
        let at = if line { zero } else { origin };
        s.op(IMAGE_FETCH, &[v4float, texel, image, at, 2, lod]);
        s.op(ACCESS_CHAIN, &[p_storage, po, outs, out_slot]);
        s.op(LOAD, &[storage_image, o, po]);
        s.op(IMAGE_WRITE, &[o, coord, texel]);
    }
    s.op(RETURN, &[]);
    s.op(FUNCTION_END, &[]);
    s.0[3] = next;
    s.0
}

struct Pass {
    ctx: &'static VkContext,
    set_0: &'static IndexedDescriptors,
    out: NativeImage,
    out_view: VkImageView,
    out_slot: u32,
    sampled: u32,
    storage: u32,
    layout: VkPipelineLayout,
}

impl Pass {
    fn new(ctx: &'static VkContext, set_0: &'static IndexedDescriptors) -> Self {
        let out = NativeImage::create(
            ctx,
            NativeImageDesc {
                usage: VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                ..NativeImageDesc::tex2d(2, READS, 1, 1)
            },
        )
        .expect("the output image");
        let out_view = out
            .create_custom_view(
                VK_IMAGE_VIEW_TYPE_2D,
                VK_FORMAT_R32G32B32A32_SFLOAT,
                VkComponentMapping::default(),
                VkImageSubresourceRange {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    baseMipLevel: 0,
                    levelCount: 1,
                    baseArrayLayer: 0,
                    layerCount: 1,
                },
            )
            .expect("the output's storage view");
        let key = ImageViewKey {
            dxgi_format: 2,
            view_type: 1,
            base_mip: 0,
            mip_count: 1,
            base_layer: 0,
            layer_count: 1,
            swizzle_mapping: 0x1688,
            usage: VK_IMAGE_USAGE_STORAGE_BIT,
            min_lod: 0,
            plane_slice: 0,
        };
        let words = set_0
            .storage_image_slot(out_view, None, key, VK_FORMAT_R32G32B32A32_SFLOAT as u32, 1)
            .expect("the output's storage slot");
        let sdim = view_type_to_sdim(1, false);
        let layouts = set_0.set_layouts();
        let info = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            setLayoutCount: layouts.len() as u32,
            pSetLayouts: layouts.as_ptr(),
            pushConstantRangeCount: 0,
            pPushConstantRanges: std::ptr::null(),
        };
        let mut layout = VK_NULL_HANDLE;
        // SAFETY: set 0's layout, live for the process.
        let res = unsafe {
            (ctx.dev.create_pipeline_layout)(ctx.device, &info, std::ptr::null(), &mut layout)
        };
        VkError::check("vkCreatePipelineLayout", res).expect("the pass's layout");
        Self {
            ctx,
            set_0,
            out,
            out_view,
            out_slot: words.slot[2],
            sampled: sampled_binding(dxgi_numeric_class(FORMAT), sdim),
            storage: storage_binding(dxgi_numeric_class(2), sdim_to_udim(sdim)),
            layout,
        }
    }

    fn run(&self, reads: &[Read]) -> Vec<[u8; 4]> {
        let words = program(self.sampled, self.storage, self.out_slot, reads);
        self.run_words(&words, reads.len())
    }

    fn run_line(&self, reads: &[Read]) -> Vec<[u8; 4]> {
        let sampled = sampled_binding(dxgi_numeric_class(FORMAT), SDIM_1D);
        let words = program_of(sampled, self.storage, self.out_slot, reads, true);
        self.run_words(&words, reads.len())
    }

    fn run_words(&self, words: &[u32], reads: usize) -> Vec<[u8; 4]> {
        let ctx = self.ctx;
        let module_info = VkShaderModuleCreateInfo {
            sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            codeSize: words.len() * 4,
            pCode: words.as_ptr(),
        };
        let mut module = VK_NULL_HANDLE;
        // SAFETY: the program's words, live for the call.
        let res = unsafe {
            (ctx.dev.create_shader_module)(ctx.device, &module_info, std::ptr::null(), &mut module)
        };
        VkError::check("vkCreateShaderModule", res).expect("the pass's program");
        let info = VkComputePipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            stage: VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: std::ptr::null(),
                flags: 0,
                stage: VK_SHADER_STAGE_COMPUTE_BIT,
                module,
                pName: c"main".as_ptr(),
                pSpecializationInfo: std::ptr::null(),
            },
            layout: self.layout,
            basePipelineHandle: VK_NULL_HANDLE,
            basePipelineIndex: -1,
        };
        let mut pipeline = VK_NULL_HANDLE;
        // SAFETY: a module and a layout made here.
        let res = unsafe {
            (ctx.dev.create_compute_pipelines)(
                ctx.device,
                VK_NULL_HANDLE,
                1,
                &info,
                std::ptr::null(),
                &mut pipeline,
            )
        };
        VkError::check("vkCreateComputePipelines", res).expect("the pass's pipeline");
        let bytes = u64::from(READS) * 16;
        let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        let buffer = ctx
            .create_buffer(bytes, VK_BUFFER_USAGE_TRANSFER_DST_BIT, host, false)
            .expect("a readback buffer");
        ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            cmd_transition_image(
                ctx,
                cmd,
                self.out.image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_UNDEFINED,
                VK_IMAGE_LAYOUT_GENERAL,
                VK_PIPELINE_STAGE_2_NONE,
                VK_ACCESS_2_NONE,
                VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
            );
            // SAFETY: the pipeline and set 0 live through the submission, done on return.
            unsafe {
                (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
                self.set_0
                    .bind(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, self.layout);
                (ctx.dev.cmd_dispatch)(cmd, 1, 1, 1);
            }
            barrier(ctx, cmd);
            let region = VkBufferImageCopy2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                pNext: std::ptr::null(),
                bufferOffset: 0,
                bufferRowLength: 0,
                bufferImageHeight: 0,
                imageSubresource: VkImageSubresourceLayers {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    mipLevel: 0,
                    baseArrayLayer: 0,
                    layerCount: 1,
                },
                imageOffset: VkOffset3D::default(),
                imageExtent: VkExtent3D {
                    width: READS,
                    height: 1,
                    depth: 1,
                },
            };
            let copy = VkCopyImageToBufferInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                pNext: std::ptr::null(),
                srcImage: self.out.image,
                srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
                dstBuffer: buffer.buffer,
                regionCount: 1,
                pRegions: &region,
            };
            // SAFETY: the output image in the general layout, the buffer of its bytes.
            unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
            barrier(ctx, cmd);
            Ok(())
        })
        .expect("the pass");
        // SAFETY: the mapped buffer, written by the copy just finished.
        let floats =
            unsafe { std::slice::from_raw_parts(buffer.mapped.cast::<f32>(), READS as usize * 4) }
                .to_vec();
        ctx.destroy_buffer_alloc(buffer);
        // SAFETY: made here; the submission that used them is done.
        unsafe {
            (ctx.dev.destroy_pipeline)(ctx.device, pipeline, std::ptr::null());
            (ctx.dev.destroy_shader_module)(ctx.device, module, std::ptr::null());
        }
        floats
            .chunks(4)
            .take(reads)
            .map(|c| std::array::from_fn(|i| (c[i] * 255.0).round() as u8))
            .collect()
    }
}

#[test]
fn the_slots_of_a_handle_show_its_next_texture_with_no_write_of_the_titles() {
    let Ok(ctx) = VkContext::global() else {
        eprintln!("handle views: skipped, no Vulkan context");
        return;
    };
    eprintln!("handle views: adapter {}", ctx.device_name);
    let set_0 = match IndexedDescriptors::for_test(ctx, 64) {
        Ok(set_0) => &*Box::leak(Box::new(set_0)),
        Err(VkError::Unsupported(why)) => {
            eprintln!("handle views: skipped, set 0 is not made here: {why}");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    let retired = Retired::default();
    let keep = retired.clone();
    let host = HostTextures::new(ctx, move |r| keep.0.lock().unwrap().push(r));
    let lingering = Lingering::default();
    let linger = lingering.clone();
    let views = HandleViews::new(CardViews::new(ctx, set_0), move |g| {
        linger.lock().unwrap().push(g)
    });
    let pass = Pass::new(ctx, set_0);

    let h = HANDLE | 1 << 24 | 5;
    views.open(h);

    let all = title_view(h, 0);
    let some = title_view(h, 2);
    let mut heap = [[0u32; 8]; 4];
    let all_words =
        publish(&views, &all, &mut heap[0]).expect("a slot for the view of every level");
    let some_words =
        publish(&views, &some, &mut heap[2]).expect("a slot for the view from level 2");
    assert_eq!(publish(&views, &all, &mut heap[1]), Some(all_words));
    assert_eq!(publish(&views, &some, &mut heap[3]), Some(some_words));
    assert_eq!(heap, [all_words, all_words, some_words, some_words]);
    assert_eq!(views.counts().placeholders, 2);
    let firsts = heap.map(|w| Read { slot: w[1], lod: 0 });
    assert_eq!(pass.run(&firsts), [[0; 4]; 4], "the dummy");
    eprintln!("handle views: before the first show, the slots read as the dummy");

    let a = texture(ctx, &host, 1, 0);
    let ida = a.id();
    let mut seam = &views;
    seam.shows(h, 0, &a, 1, false);
    assert_eq!(views.counts().repointed, 2, "the placeholders' slots");
    lingering.lock().unwrap().clear();
    assert_eq!(publish(&views, &all, &mut heap[0]), Some(all_words));
    let reads = [
        Read {
            slot: all_words[1],
            lod: 0,
        },
        Read {
            slot: all_words[1],
            lod: 3,
        },
        Read {
            slot: some_words[1],
            lod: 0,
        },
        Read {
            slot: some_words[1],
            lod: 1,
        },
    ];
    let expect = |n: u32, levels: [u32; 4]| levels.map(|l| colour(n, l)).to_vec();
    assert_eq!(pass.run(&reads), expect(1, [0, 3, 2, 3]), "texture A");
    eprintln!("handle views: the slots show texture A, levels 0, 3, 2, 3");

    let b = texture(ctx, &host, 2, 0);
    let idb = b.id();
    seam.shows(h, 0, &b, 2, false);
    drop(a);
    assert_eq!(views.counts().repointed, 4);
    assert_eq!(pass.run(&reads), expect(2, [0, 3, 2, 3]), "texture B");
    assert_eq!(
        publish(&views, &all, &mut heap[0]),
        Some(all_words),
        "the title's words still name the slot"
    );
    assert_eq!(publish(&views, &some, &mut heap[2]), Some(some_words));
    assert_eq!(heap, [all_words, all_words, some_words, some_words]);
    eprintln!("handle views: repointed, the same slots show texture B");

    assert!(
        !retired.holds(ida),
        "A let go before the lists that read it are done"
    );
    assert_eq!(host.counts().destroyed, 0);
    let gone = std::mem::take(&mut *lingering.lock().unwrap());
    assert_eq!(gone.len(), 1);
    drop(gone);
    assert_eq!(retired.drain(), [ida]);
    assert_eq!(host.counts().destroyed, 1);

    let c = texture(ctx, &host, 3, 2);
    let idc = c.id();
    seam.shows(h, 2, &c, 3, false);
    drop(b);
    assert_eq!(pass.run(&reads), expect(3, [2, 5, 2, 3]), "texture C");
    assert_eq!(views.counts().clamped, 1);
    lingering.lock().unwrap().clear();
    assert_eq!(retired.drain(), [idb]);
    eprintln!("handle views: texture C of levels 2 to 6, the view of every level from its first");

    let stale = HANDLE | 2 << 24 | 6;
    views.open(stale);
    views.release(stale);
    let d = texture(ctx, &host, 4, 0);
    let before = views.counts();
    seam.shows(stale, 0, &d, 4, false);
    let after = views.counts();
    assert_eq!(after.stale_shows, before.stale_shows + 1);
    assert_eq!(
        (after.made, after.repointed),
        (before.made, before.repointed)
    );
    assert_eq!(
        Arc::strong_count(&d),
        1,
        "nothing keeps the stale show's texture"
    );
    assert_eq!(pass.run(&reads), expect(3, [2, 5, 2, 3]), "still texture C");
    drop(d);
    assert_eq!(retired.drain().len(), 1);
    eprintln!("handle views: a show of a handle released changes nothing");

    views.release(h);
    drop(c);
    assert!(!retired.holds(idc));
    lingering.lock().unwrap().clear();
    assert_eq!(retired.drain(), [idc]);
    let counts = host.counts();
    assert_eq!(counts.made, counts.destroyed, "a texture left");
    assert_eq!(host.heap().images(), 0);
    eprintln!("handle views: {:?}", views.counts());
    // SAFETY: made here; no list reads the output any more.
    unsafe {
        (ctx.dev.destroy_pipeline_layout)(ctx.device, pass.layout, std::ptr::null());
    }
    set_0.unregister_image_view(pass.out_view);
    // SAFETY: as above; its slot points at the dummy.
    unsafe { (ctx.dev.destroy_image_view)(ctx.device, pass.out_view, std::ptr::null()) };
}

#[test]
fn a_handles_slots_show_its_next_texture_only_once_the_prologue_that_writes_it_retired() {
    use crate::d3d12x::host_textures::Model;
    use crate::d3d12x::streamed_textures::{Kind, Range};
    use crate::vk::retile::GpuRetiler;

    let Ok(ctx) = VkContext::global() else {
        eprintln!("handle views: skipped, no Vulkan context");
        return;
    };
    eprintln!("handle views: adapter {}", ctx.device_name);
    let set_0 = match IndexedDescriptors::for_test(ctx, 64) {
        Ok(set_0) => &*Box::leak(Box::new(set_0)),
        Err(VkError::Unsupported(why)) => {
            eprintln!("handle views: skipped, set 0 is not made here: {why}");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    let retiler = GpuRetiler::new(ctx).expect("GpuRetiler::new");
    let retired = Retired::default();
    let keep = retired.clone();
    let host = HostTextures::new(ctx, move |r| keep.0.lock().unwrap().push(r));
    let lingering = Lingering::default();
    let linger = lingering.clone();
    let views = HandleViews::new(CardViews::new(ctx, set_0), move |g| {
        linger.lock().unwrap().push(g)
    });
    let pass = Pass::new(ctx, set_0);
    let model = Model::default();
    let range = Range {
        kind: Kind::InPlace,
        texinfo: 0x1000,
        class: 0,
        desc: [0; 14],
        first: 0,
        size: 1 << 20,
        levels: LEVELS,
        slices: 1,
        shifted: false,
    };

    let a = texture(ctx, &host, 1, 0);
    assert!(a.take_init(), "A's layout is the clear's");
    let h = model.hand_out(&range, Some(a.clone()));
    views.open(h);
    let all = title_view(h, 0);
    let mut heap = [[0u32; 8]; 1];
    let words = publish(&views, &all, &mut heap[0]).expect("a slot for the view of every level");
    model.issued(h);
    let ops = model.take();
    let mut recorded = None;
    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        recorded = Some(host.record(&model, &retiler, cmd, ops));
        Ok(())
    })
    .expect("A's show");
    let (sent, shows) = recorded.expect("recorded").submitted();
    shows.made(&mut &views, false);
    drop(sent);
    let reads = [
        Read {
            slot: words[1],
            lod: 0,
        },
        Read {
            slot: words[1],
            lod: 2,
        },
    ];
    let of_a = vec![colour(1, 0), colour(1, 2)];
    assert_eq!(pass.run(&reads), of_a, "texture A");

    let full = NativeImageDesc::tex2d(FORMAT, SIDE, SIDE, LEVELS);
    let b = host.create(&full, 2).expect("texture B");
    model.set_levels(h, 2, Some(b.clone()));
    model.issued(h);
    let ops = model.take();
    assert_eq!(ops.len(), 2, "a copy and a show");
    let (shows_tx, shows_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let (before, shows) = std::thread::scope(|scope| {
        let (model, host, retiler) = (&model, &host, &retiler);
        let sender = scope.spawn(move || {
            let mut sent = None;
            ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
                let recorded = host.record(model, retiler, cmd, ops);
                let (held, shows) = recorded.submitted();
                sent = Some(held);
                shows_tx.send(shows).expect("the test");
                let _ = go_rx.recv();
                Ok(())
            })
            .expect("B's prologue");
            drop(sent);
        });
        let shows = shows_rx.recv().expect("the sender");
        let before = pass.run(&reads);
        go_tx.send(()).expect("the sender");
        sender.join().expect("the sender");
        (before, shows)
    });
    assert_eq!(
        before, of_a,
        "before the prologue that writes B retired, the slots still show A"
    );
    eprintln!("handle views: B's prologue held back: the slots read A, levels 0 and 2");
    assert_eq!(
        (views.counts().shows, host.counts().shows),
        (1, 1),
        "B's show not made"
    );
    let ida = a.id();
    drop(a);
    assert!(!retired.holds(ida), "A let go while the views show it");
    shows.made(&mut &views, false);
    assert_eq!((views.counts().shows, host.counts().shows), (2, 2));
    assert_eq!(
        pass.run(&reads),
        [colour(1, 2), colour(1, 4)],
        "once it retired, B: its first level is title level 2"
    );
    eprintln!("handle views: B's prologue retired: the slots read B, levels 2 and 4");
    assert!(!retired.holds(ida), "A let go before the lists that could read it");
    lingering.lock().unwrap().clear();
    assert_eq!(retired.drain(), [ida], "then A goes");

    let c = texture(ctx, &host, 3, 0);
    assert!(c.take_init(), "C's layout is the clear's");
    let idc = c.id();
    let h2 = model.hand_out(&range, Some(c));
    views.open(h2);
    model.issued(h2);
    let ops = model.take();
    let mut recorded = None;
    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        recorded = Some(host.record(&model, &retiler, cmd, ops));
        Ok(())
    })
    .expect("C's show");
    let (sent, shows) = recorded.expect("recorded").submitted();
    drop(sent);
    model.release(h2);
    views.release(h2);
    let stale = views.counts().stale_shows;
    assert!(!retired.holds(idc), "the pending show holds C");
    shows.made(&mut &views, false);
    assert_eq!(views.counts().stale_shows, stale + 1);
    assert_eq!(retired.drain(), [idc], "C let go with its show");
    assert_eq!(pass.run(&reads), [colour(1, 2), colour(1, 4)], "still B");

    drop(b);
    model.release(h);
    views.release(h);
    lingering.lock().unwrap().clear();
    retired.drain();
    let counts = host.counts();
    assert_eq!(counts.made, counts.destroyed, "a texture left");
    // SAFETY: made here; no list reads the output any more.
    unsafe {
        (ctx.dev.destroy_pipeline_layout)(ctx.device, pass.layout, std::ptr::null());
    }
    set_0.unregister_image_view(pass.out_view);
    // SAFETY: as above; its slot points at the dummy.
    unsafe { (ctx.dev.destroy_image_view)(ctx.device, pass.out_view, std::ptr::null()) };
}

#[test]
fn a_1d_handles_slot_reads_its_textures_through_a_1d_image() {
    let Ok(ctx) = VkContext::global() else {
        eprintln!("handle views: skipped, no Vulkan context");
        return;
    };
    eprintln!("handle views: adapter {}", ctx.device_name);
    let set_0 = match IndexedDescriptors::for_test(ctx, 64) {
        Ok(set_0) => &*Box::leak(Box::new(set_0)),
        Err(VkError::Unsupported(why)) => {
            eprintln!("handle views: skipped, set 0 is not made here: {why}");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    let retired = Retired::default();
    let keep = retired.clone();
    let host = HostTextures::new(ctx, move |r| keep.0.lock().unwrap().push(r));
    let lingering = Lingering::default();
    let linger = lingering.clone();
    let views = HandleViews::new(CardViews::new(ctx, set_0), move |g| {
        linger.lock().unwrap().push(g)
    });
    let pass = Pass::new(ctx, set_0);
    let full = NativeImageDesc {
        image_type: VK_IMAGE_TYPE_1D,
        ..NativeImageDesc::tex2d_array(FORMAT, SIDE, 1, 1, LEVELS)
    };

    let h = HANDLE | 1 << 24 | 9;
    views.open(h);
    let line = title_view_of(&resource_words_of(2, 1), 2, h, 0);
    assert_eq!(line.key.view_type, VK_IMAGE_VIEW_TYPE_1D);
    let mut heap = [[0u32; 8]; 1];
    let words = publish(&views, &line, &mut heap[0]).expect("a slot for the 1D view");
    assert_eq!(words[0] & 0xF, SDIM_1D, "the handle names the 1D array");
    assert_eq!(views.counts().placeholders, 1);
    let at = |lod| Read {
        slot: words[1],
        lod,
    };
    assert_eq!(pass.run_line(&[at(0)]), [[0; 4]], "the 1D dummy");
    let one_live = ArraySlots {
        live: 1,
        held: 0,
        capacity: 192,
        full: 0,
    };
    assert_eq!(set_0.sampled_census(SDIM_1D), one_live, "the placeholder's slot is the 1D array's");
    eprintln!("handle views: before the first show, the 1D slot reads as the dummy");

    let a = texture_of(ctx, &host, &full, 1, 0);
    let ida = a.id();
    let mut seam = &views;
    seam.shows(h, 0, &a, 1, false);
    assert_eq!(views.counts().repointed, 1, "the placeholder's slot");
    assert_eq!(views.counts().unmade, 0, "a 1D view of the 1D texture");
    assert_eq!(
        pass.run_line(&[at(0), at(3)]),
        [colour(1, 0), colour(1, 3)],
        "texture A, levels 0 and 3"
    );
    eprintln!("handle views: the 1D slot shows texture A, levels 0 and 3");

    let c = texture_of(ctx, &host, &full, 3, 2);
    seam.shows(h, 2, &c, 2, false);
    drop(a);
    assert_eq!(
        pass.run_line(&[at(0), at(3)]),
        [colour(3, 2), colour(3, 5)],
        "texture C of levels 2 to 6"
    );
    assert_eq!(publish(&views, &line, &mut heap[0]), Some(words));
    lingering.lock().unwrap().clear();
    assert_eq!(retired.drain(), [ida]);
    assert_eq!(set_0.sampled_census(SDIM_1D), one_live, "the shows kept the slot");
    eprintln!("handle views: texture C, the 1D slot from its first level");

    views.release(h);
    drop(c);
    lingering.lock().unwrap().clear();
    assert_eq!(retired.drain().len(), 1);
    let census = set_0.sampled_census(SDIM_1D);
    assert!(
        census.live == 0 && census.held <= 1 && census.capacity == 192 && census.full == 0,
        "the released slot is no view's: {census:?}"
    );
    let counts = host.counts();
    assert_eq!(counts.made, counts.destroyed, "a texture left");
    // SAFETY: made here; no list reads the output any more.
    unsafe {
        (ctx.dev.destroy_pipeline_layout)(ctx.device, pass.layout, std::ptr::null());
    }
    set_0.unregister_image_view(pass.out_view);
    // SAFETY: as above; its slot points at the dummy.
    unsafe { (ctx.dev.destroy_image_view)(ctx.device, pass.out_view, std::ptr::null()) };
}

#[test]
fn the_pass_program_is_valid_spirv() {
    let reads = [Read { slot: 3, lod: 0 }, Read { slot: 1, lod: 2 }];
    validate(&program(sampled_binding(0, 1), storage_binding(0, 1), 2, &reads));
    validate(&program_of(
        sampled_binding(0, SDIM_1D),
        storage_binding(0, 1),
        2,
        &reads,
        true,
    ));
}

fn validate(words: &[u32]) {
    use std::io::Write;
    let mut child = std::process::Command::new("spirv-val")
        .args(["--target-env", "vulkan1.1", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spirv-val from SPIRV-Tools on PATH");
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    child
        .stdin
        .take()
        .expect("spirv-val's input")
        .write_all(&bytes)
        .expect("the program to spirv-val");
    let out = child.wait_with_output().expect("spirv-val");
    assert!(
        out.status.success(),
        "spirv-val: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
