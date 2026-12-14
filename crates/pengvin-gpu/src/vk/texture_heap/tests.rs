use std::collections::BTreeMap;

use super::{BLOCK, HeapImage, Stats, TextureHeap};
use crate::vk::context::{VkBufferAlloc, VkContext};
use crate::vk::ffi::*;
use crate::vk::retile::cmd_transition_image;

const FORMATS: [(VkFormat, u64, &str); 3] = [
    (VK_FORMAT_BC1_RGBA_UNORM_BLOCK, 8, "BC1"),
    (VK_FORMAT_BC3_UNORM_BLOCK, 16, "BC3"),
    (VK_FORMAT_BC7_UNORM_BLOCK, 16, "BC7"),
];

const MIB: u64 = 1 << 20;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.below(i as u64 + 1) as usize);
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Texture {
    format: usize,
    width: u32,
    height: u32,
    mips: u32,
}

impl Texture {
    fn info(&self) -> VkImageCreateInfo {
        VkImageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            imageType: VK_IMAGE_TYPE_2D,
            format: FORMATS[self.format].0,
            extent: VkExtent3D {
                width: self.width,
                height: self.height,
                depth: 1,
            },
            mipLevels: self.mips,
            arrayLayers: 1,
            samples: VK_SAMPLE_COUNT_1_BIT,
            tiling: VK_IMAGE_TILING_OPTIMAL,
            usage: VK_IMAGE_USAGE_SAMPLED_BIT
                | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
            sharingMode: VK_SHARING_MODE_EXCLUSIVE,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
            initialLayout: VK_IMAGE_LAYOUT_UNDEFINED,
        }
    }

    fn extent(&self, level: u32) -> (u32, u32) {
        ((self.width >> level).max(1), (self.height >> level).max(1))
    }

    fn level_bytes(&self, level: u32) -> u64 {
        let (w, h) = self.extent(level);
        u64::from(w.div_ceil(4)) * u64::from(h.div_ceil(4)) * FORMATS[self.format].1
    }

    fn bytes(&self) -> u64 {
        (0..self.mips).map(|l| self.level_bytes(l)).sum()
    }
}

fn properties(ctx: &VkContext) -> VkPhysicalDeviceProperties {
    let mut p: VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
    unsafe { (ctx.inst.get_physical_device_properties)(ctx.physical_device, &mut p) };
    p
}

fn check_binds(ctx: &VkContext, images: &[(Texture, HeapImage)]) {
    let mut by_memory: BTreeMap<VkDeviceMemory, Vec<(u64, u64)>> = BTreeMap::new();
    for (texture, image) in images {
        let req = image.requirements;
        assert_eq!(
            image.offset % req.alignment,
            0,
            "{texture:?} at {:#x}, alignment {:#x}",
            image.offset,
            req.alignment
        );
        assert_ne!(
            req.memoryTypeBits & (1 << image.memory_type),
            0,
            "{texture:?}: type {} not in {:#x}",
            image.memory_type,
            req.memoryTypeBits
        );
        let flags = ctx.memory_properties.memoryTypes[image.memory_type as usize].propertyFlags;
        assert_ne!(
            flags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
            0,
            "{texture:?}: type {} is not the card's",
            image.memory_type
        );
        if image.own_memory() {
            assert!(
                req.size > BLOCK && image.offset == 0,
                "{texture:?}: {} bytes have memory of their own",
                req.size
            );
        } else {
            assert!(
                image.offset + req.size <= BLOCK,
                "{texture:?} reaches past its block"
            );
        }
        by_memory
            .entry(image.memory)
            .or_default()
            .push((image.offset, req.size));
    }
    for ranges in by_memory.values_mut() {
        ranges.sort_unstable();
        for pair in ranges.windows(2) {
            assert!(
                pair[0].0 + pair[0].1 <= pair[1].0,
                "{:#x}+{:#x} overlaps {:#x}",
                pair[0].0,
                pair[0].1,
                pair[1].0
            );
        }
    }
}

fn pattern(len: u64, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed.wrapping_add(0x9E37_79B9_7F4A_7C15));
    let mut out = vec![0u8; len as usize];
    for chunk in out.chunks_mut(8) {
        chunk.copy_from_slice(&rng.next().to_le_bytes()[..chunk.len()]);
    }
    out
}

fn host_buffer(ctx: &VkContext, size: u64, usage: VkFlags) -> VkBufferAlloc {
    let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    ctx.create_buffer(size.max(16), usage, host, false)
        .expect("host buffer")
}

fn regions(texture: &Texture, base: u64) -> Vec<VkBufferImageCopy2> {
    let mut at = base;
    (0..texture.mips)
        .map(|level| {
            let (width, height) = texture.extent(level);
            let region = VkBufferImageCopy2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                pNext: std::ptr::null(),
                bufferOffset: at,
                bufferRowLength: 0,
                bufferImageHeight: 0,
                imageSubresource: VkImageSubresourceLayers {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    mipLevel: level,
                    baseArrayLayer: 0,
                    layerCount: 1,
                },
                imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
                imageExtent: VkExtent3D {
                    width,
                    height,
                    depth: 1,
                },
            };
            at += texture.level_bytes(level);
            region
        })
        .collect()
}

fn write_and_read_back(ctx: &'static VkContext, images: &[&(Texture, HeapImage)]) {
    let total: u64 = images.iter().map(|(t, _)| t.bytes()).sum();
    let staging = host_buffer(ctx, total, VK_BUFFER_USAGE_TRANSFER_SRC_BIT);
    let readback = host_buffer(ctx, total, VK_BUFFER_USAGE_TRANSFER_DST_BIT);
    let mut expected = Vec::with_capacity(total as usize);
    for (i, (texture, _)) in images.iter().enumerate() {
        expected.extend(pattern(texture.bytes(), 0x7e47 + i as u64));
    }
    unsafe { std::ptr::copy_nonoverlapping(expected.as_ptr(), staging.mapped, expected.len()) };
    let mut base = 0;
    let mut copies = Vec::new();
    for (texture, image) in images {
        copies.push((image.image, regions(texture, base)));
        base += texture.bytes();
    }
    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        for (image, regions) in &copies {
            cmd_transition_image(
                ctx,
                cmd,
                *image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_UNDEFINED,
                VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT,
                0,
                VK_PIPELINE_STAGE_2_COPY_BIT,
                VK_ACCESS_2_TRANSFER_WRITE_BIT,
            );
            let copy = VkCopyBufferToImageInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
                pNext: std::ptr::null(),
                srcBuffer: staging.buffer,
                dstImage: *image,
                dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                regionCount: regions.len() as u32,
                pRegions: regions.as_ptr(),
            };
            unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &copy) };
        }
        for (image, regions) in &copies {
            cmd_transition_image(
                ctx,
                cmd,
                *image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                VK_PIPELINE_STAGE_2_COPY_BIT,
                VK_ACCESS_2_TRANSFER_WRITE_BIT,
                VK_PIPELINE_STAGE_2_COPY_BIT,
                VK_ACCESS_2_TRANSFER_READ_BIT,
            );
            let copy = VkCopyImageToBufferInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                pNext: std::ptr::null(),
                srcImage: *image,
                srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                dstBuffer: readback.buffer,
                regionCount: regions.len() as u32,
                pRegions: regions.as_ptr(),
            };
            unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
        }
        let to_host = VkMemoryBarrier2 {
            sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
            pNext: std::ptr::null(),
            srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
            srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
            dstStageMask: VK_PIPELINE_STAGE_2_HOST_BIT,
            dstAccessMask: VK_ACCESS_2_HOST_READ_BIT,
        };
        let dep = VkDependencyInfo {
            sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
            pNext: std::ptr::null(),
            dependencyFlags: 0,
            memoryBarrierCount: 1,
            pMemoryBarriers: &to_host,
            bufferMemoryBarrierCount: 0,
            pBufferMemoryBarriers: std::ptr::null(),
            imageMemoryBarrierCount: 0,
            pImageMemoryBarriers: std::ptr::null(),
        };
        unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
        Ok(())
    })
    .expect("upload and read back");
    let got = unsafe { std::slice::from_raw_parts(readback.mapped, expected.len()) };
    let mut at = 0;
    for (texture, image) in images {
        let len = texture.bytes() as usize;
        assert!(
            got[at..at + len] == expected[at..at + len],
            "{texture:?} at {:#x} read back other bytes",
            image.offset
        );
        at += len;
    }
    ctx.destroy_buffer_alloc(readback);
    ctx.destroy_buffer_alloc(staging);
}

fn line(what: &str, s: &Stats, images: u64) {
    eprintln!(
        "texture heap {what}: images={images} blocks={} (small {}) block_mib={} used_mib={:.1} largest_free_mib={:.1} own={} own_mib={:.1}",
        s.blocks,
        s.small_blocks,
        s.block_bytes / MIB,
        s.used_bytes as f64 / MIB as f64,
        s.largest_free as f64 / MIB as f64,
        s.own,
        s.own_bytes as f64 / MIB as f64,
    );
}

fn usage(ctx: &VkContext, memory_type: u32) -> Option<u64> {
    let heap = ctx.memory_properties.memoryTypes[memory_type as usize].heapIndex;
    ctx.heap_budget(heap).map(|(_, used)| used)
}

fn usage_all(ctx: &VkContext) -> Option<u64> {
    let heaps = (ctx.memory_properties.memoryHeapCount as usize).min(16);
    (0..heaps as u32)
        .filter_map(|heap| ctx.heap_budget(heap))
        .map(|(_, used)| used)
        .reduce(|a, b| a + b)
}

#[test]
fn streamed_textures_are_bound_into_blocks_that_stay() {
    let ctx = VkContext::global().expect("VkContext::global");
    let p = properties(ctx);
    let granularity = p.limitsAndSparse[48 / 8];
    let allocation_limit = (p.limitsAndSparse[32 / 8] >> 32) as u32;
    eprintln!(
        "texture heap: adapter {} bufferImageGranularity={granularity:#x} maxMemoryAllocationCount={allocation_limit}",
        ctx.device_name
    );

    let heap = TextureHeap::new(ctx);
    let calls = heap.driver_calls();
    let start = usage_all(ctx);
    let mut rng = Rng(0x7e47_4ea9);
    let small = Texture {
        format: 0,
        width: 128,
        height: 128,
        mips: 8,
    };
    let large = Texture {
        format: 2,
        width: 1024,
        height: 1024,
        mips: 11,
    };
    // One size a class, so every range freed below fits the texture made again.
    let mut textures: Vec<Texture> = [large; 8].into_iter().chain([small; 8]).collect();
    textures.push(Texture {
        format: 2,
        width: 8192,
        height: 8192,
        mips: 14,
    });
    let mut images: Vec<(Texture, HeapImage)> = textures
        .iter()
        .map(|t| (*t, heap.create(&t.info()).expect("create")))
        .collect();
    let made = heap.stats();
    line("made", &made, heap.images());
    assert_eq!(
        (calls.allocated(), calls.freed()),
        (made.blocks + made.own, 0),
        "the driver's allocations and frees for {} images in {} blocks",
        images.len(),
        made.blocks
    );
    check_binds(ctx, &images);
    let moved = match (start, usage_all(ctx)) {
        (Some(start), Some(now)) => Some(now.saturating_sub(start) / MIB),
        _ => None,
    };
    eprintln!(
        "texture heap: the card's memory in use moved {moved:?} MiB for {} MiB of blocks and {} MiB of its own",
        made.block_bytes / MIB,
        made.own_bytes / MIB
    );
    let mut alignments: BTreeMap<u64, usize> = BTreeMap::new();
    let mut types: BTreeMap<u32, usize> = BTreeMap::new();
    for (_, image) in &images {
        *alignments.entry(image.requirements.alignment).or_default() += 1;
        *types.entry(image.memory_type).or_default() += 1;
    }
    let by_format: Vec<usize> = (0..3)
        .map(|f| images.iter().filter(|(t, _)| t.format == f).count())
        .collect();
    let small = images
        .iter()
        .filter(|(_, i)| i.requirements.size <= super::ranges::SMALL_MOST);
    eprintln!(
        "texture heap: alignments {alignments:?}; memory types {types:?}; BC1/BC3/BC7 {by_format:?}; small {}",
        small.count()
    );
    assert_eq!(heap.images(), images.len() as u64);
    assert_eq!((made.own, made.blocks * BLOCK), (1, made.block_bytes));
    assert!(
        made.small_blocks >= 1 && made.blocks > made.small_blocks,
        "both classes have blocks"
    );
    let in_blocks: u64 = images
        .iter()
        .filter(|(_, i)| !i.own_memory())
        .map(|(_, i)| i.requirements.size)
        .sum();
    assert_eq!(made.used_bytes, in_blocks);

    let mut placed: Vec<&(Texture, HeapImage)> =
        images.iter().filter(|(_, i)| !i.own_memory()).collect();
    placed.sort_unstable_by_key(|(_, i)| (i.memory, i.offset));
    let pair = placed
        .windows(2)
        .find(|w| {
            w[0].1.memory == w[1].1.memory
                && (w[0].1.offset + w[0].1.requirements.size)
                    .next_multiple_of(w[1].1.requirements.alignment)
                    == w[1].1.offset
                && w[0].0.bytes() + w[1].0.bytes() <= 8 * MIB
                && w[0].1.requirements.size > super::ranges::SMALL_MOST
        })
        .expect("two neighbours in a block");
    let small = placed
        .iter()
        .find(|(_, i)| i.requirements.size <= super::ranges::SMALL_MOST)
        .expect("a small texture");
    eprintln!(
        "texture heap: written and read back: {:?} at {:#x}, its neighbour {:?} at {:#x}, small {:?} at {:#x}",
        pair[0].0, pair[0].1.offset, pair[1].0, pair[1].1.offset, small.0, small.1.offset
    );
    write_and_read_back(ctx, &[pair[0], pair[1], small]);

    let mut order: Vec<usize> = (0..images.len()).collect();
    rng.shuffle(&mut order);
    let own_at = images.len() - 1;
    let pos = order.iter().position(|&i| i == own_at).unwrap();
    order.swap(pos, 0);
    let mut freed: Vec<Texture> = Vec::new();
    let mut kept = Vec::new();
    let mut taken: Vec<Option<(Texture, HeapImage)>> = images.drain(..).map(Some).collect();
    for &i in &order[..taken.len() / 2] {
        let (texture, image) = taken[i].take().unwrap();
        heap.destroy(image);
        freed.push(texture);
    }
    kept.extend(taken.into_iter().flatten());
    let half = heap.stats();
    line("half freed", &half, heap.images());
    assert_eq!((half.blocks, half.own), (made.blocks, 0));
    assert!(half.used_bytes < made.used_bytes);
    assert_eq!(
        (calls.allocated(), calls.freed()),
        (made.blocks + 1, 1),
        "the driver's allocations and frees with half freed"
    );

    freed.sort_unstable_by_key(|t| std::cmp::Reverse(t.bytes()));
    let mut again: Vec<(Texture, HeapImage)> = freed
        .iter()
        .map(|t| (*t, heap.create(&t.info()).expect("create again")))
        .collect();
    let remade = heap.stats();
    line("made again", &remade, heap.images());
    assert_eq!(
        remade.blocks, made.blocks,
        "a block was added while freed ranges had room"
    );
    assert_eq!(remade.block_bytes, made.block_bytes);
    assert_eq!((remade.used_bytes, remade.own), (made.used_bytes, 1));
    assert_eq!(
        (calls.allocated(), calls.freed()),
        (made.blocks + 2, 1),
        "the driver's allocations and frees made again"
    );
    kept.append(&mut again);
    check_binds(ctx, &kept);

    let memory_type = kept[0].1.memory_type;
    let before = usage(ctx, memory_type);
    let (allocated, freed) = (calls.allocated(), calls.freed());
    for (_, image) in kept {
        heap.destroy(image);
    }
    let empty = heap.stats();
    line("all destroyed", &empty, heap.images());
    assert_eq!(heap.images(), 0);
    assert_eq!(
        (empty.blocks, empty.block_bytes),
        (made.blocks, made.block_bytes)
    );
    assert_eq!(
        (empty.used_bytes, empty.own, empty.largest_free),
        (0, 0, BLOCK)
    );
    assert_eq!(
        (calls.allocated(), calls.freed()),
        (allocated, freed + 1),
        "the driver's allocations and frees with every image destroyed"
    );
    let emptied = usage(ctx, memory_type);
    drop(heap);
    let dropped = usage(ctx, memory_type);
    assert_eq!(
        (calls.allocated(), calls.freed()),
        (allocated, freed + 1 + made.blocks),
        "the driver's allocations and frees with the heap dropped"
    );
    let mib = |u: Option<u64>| u.map(|u| u / MIB);
    eprintln!(
        "texture heap: card memory in use (MiB, logged only) with every image: {:?}, all destroyed: {:?}, heap dropped: {:?}",
        mib(before),
        mib(emptied),
        mib(dropped)
    );
}

#[test]
fn the_heaps_lock_is_not_held_while_the_driver_allocates() {
    let ctx = VkContext::global().expect("VkContext::global");
    let heap = TextureHeap::new(ctx);
    let small = Texture {
        format: 0,
        width: 256,
        height: 256,
        mips: 9,
    };
    let large = Texture {
        format: 2,
        width: 8192,
        height: 8192,
        mips: 14,
    };
    let allocations = std::cell::Cell::new(0);
    let allocate = |size, memory_type, op| {
        assert!(
            heap.state.try_lock().is_ok(),
            "{op}: the heap's lock is held while the driver allocates"
        );
        allocations.set(allocations.get() + 1);
        heap.allocate(size, memory_type, op)
    };
    let images: Vec<HeapImage> = [small, small, large]
        .iter()
        .map(|t| heap.create_with(&t.info(), allocate).expect("create"))
        .collect();
    assert_eq!(allocations.get(), 2);
    assert!(!images[0].own_memory() && !images[1].own_memory() && images[2].own_memory());
    assert_eq!(images[0].memory, images[1].memory);
    for image in images {
        heap.destroy(image);
    }
    assert_eq!(heap.images(), 0);
}
