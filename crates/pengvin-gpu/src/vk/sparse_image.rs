#![allow(dead_code)] // Part 1/2: the decisions are ported and tested before the device path uses them.

use super::ffi::{
    VK_IMAGE_TYPE_2D, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT,
    VK_SAMPLE_COUNT_1_BIT, VkFlags, VkSparseImageMemoryRequirements, VK_SUCCESS,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shape {
    pub levels: u32,
    pub tail_first: u32,
    pub tail_size: u64,
    pub meta_size: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Missing {
    pub meta: bool,
    pub tail: bool,
    pub levels: Vec<u32>,
}

impl Missing {
    pub(crate) fn is_empty(&self) -> bool {
        !self.meta && !self.tail && self.levels.is_empty()
    }
}

impl Shape {
    pub(crate) fn missing(
        &self,
        mip: u32,
        bound: impl Fn(u32) -> bool,
        tail_bound: bool,
        meta_bound: bool,
    ) -> Missing {
        let target = mip.min(self.levels.saturating_sub(1));
        Missing {
            meta: self.meta_size > 0 && !meta_bound,
            tail: self.tail_size > 0 && self.tail_first < self.levels && !tail_bound,
            levels: (target..self.tail_first.min(self.levels)).filter(|&m| !bound(m)).collect(),
        }
    }
}

pub(crate) fn level_bytes(width: u32, height: u32, granularity: (u32, u32), block: u64) -> u64 {
    let across = u64::from(width.max(1).div_ceil(granularity.0.max(1)));
    let down = u64::from(height.max(1).div_ceil(granularity.1.max(1)));
    across.saturating_mul(down).saturating_mul(block)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Desc {
    pub image_type: u32,
    pub array_layers: u32,
    pub samples: u32,
    pub is_cube: bool,
    pub depth_stencil: bool,
    pub mip_levels: u32,
    pub width: u32,
    pub height: u32,
    pub usage: VkFlags,
}

pub(crate) fn sparse_images_missing(binding: bool, residency_2d: bool, graphics_sparse: bool) -> Option<&'static str> {
    if !binding {
        Some("sparseBinding")
    } else if !residency_2d {
        Some("sparseResidencyImage2D")
    } else if !graphics_sparse {
        Some("a graphics queue family with VK_QUEUE_SPARSE_BINDING_BIT")
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Probe {
    pub tail_first: u32,
    pub tail_size: u64,
    pub granularity: (u32, u32),
    pub block: u64,
    pub sparse_size: u64,
}

pub(crate) fn probe(ctx: &super::context::VkContext, image: super::ffi::VkImage) -> Result<Probe, Refusal> {
    let mut reqs = super::ffi::VkMemoryRequirements::default();
    unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, image, &mut reqs) };
    let mut count = 0u32;
    unsafe {
        (ctx.dev.get_image_sparse_memory_requirements)(ctx.device, image, &mut count, std::ptr::null_mut())
    };
    let mut sparse_reqs = vec![VkSparseImageMemoryRequirements::default(); count as usize];
    if count > 0 {
        unsafe {
            (ctx.dev.get_image_sparse_memory_requirements)(ctx.device, image, &mut count, sparse_reqs.as_mut_ptr())
        };
        sparse_reqs.truncate(count as usize);
    }
    let color = sparse_reqs
        .iter()
        .find(|r| r.formatProperties.aspectMask & super::ffi::VK_IMAGE_ASPECT_COLOR_BIT != 0);
    if let Some(why) = driver_refusal(VK_SUCCESS, reqs.alignment, color) {
        return Err(why);
    }
    let color = color.ok_or(Refusal::NoColorAspect)?;
    Ok(Probe {
        tail_first: color.imageMipTailFirstLod,
        tail_size: color.imageMipTailSize,
        granularity: (color.formatProperties.imageGranularity.width, color.formatProperties.imageGranularity.height),
        block: reqs.alignment,
        sparse_size: reqs.size,
    })
}

pub(crate) fn ineligible(desc: Desc) -> Option<Refusal> {
    Some(if desc.image_type != VK_IMAGE_TYPE_2D {
        Refusal::NotTwoD
    } else if desc.array_layers != 1 {
        Refusal::Layers
    } else if desc.samples > VK_SAMPLE_COUNT_1_BIT {
        Refusal::Samples
    } else if desc.is_cube {
        Refusal::Cube
    } else if desc.depth_stencil {
        Refusal::DepthStencil
    } else if desc.mip_levels <= 1 {
        Refusal::OneLevel
    } else if desc.width < 128 && desc.height < 128 {
        Refusal::Small
    } else if desc.usage & (VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT) != 0 {
        Refusal::Attachment
    } else {
        return None;
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    NotTwoD,
    Layers,
    Samples,
    Cube,
    DepthStencil,
    OneLevel,
    Small,
    Attachment,
    Create,
    NoColorAspect,
    NoBlock,
    AllInTail,
    Views,
}

pub(crate) fn driver_refusal(
    res: super::ffi::VkResult,
    alignment: u64,
    color: Option<&VkSparseImageMemoryRequirements>,
) -> Option<Refusal> {
    if res != VK_SUCCESS {
        return Some(Refusal::Create);
    }
    let Some(color) = color else {
        return Some(Refusal::NoColorAspect);
    };
    let g = color.formatProperties.imageGranularity;
    if alignment == 0 || g.width == 0 || g.height == 0 {
        return Some(Refusal::NoBlock);
    }
    (color.imageMipTailFirstLod == 0).then_some(Refusal::AllInTail)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHAPE: Shape = Shape { levels: 11, tail_first: 7, tail_size: 64 << 10, meta_size: 0 };

    #[test]
    fn a_level_binds_every_coarser_level_and_the_tail() {
        assert_eq!(
            SHAPE.missing(2, |_| false, false, false),
            Missing { meta: false, tail: true, levels: vec![2, 3, 4, 5, 6] }
        );
        assert_eq!(
            SHAPE.missing(2, |m| m >= 4, true, false),
            Missing { meta: false, tail: false, levels: vec![2, 3] }
        );
        assert!(SHAPE.missing(2, |m| m >= 2, true, false).is_empty());
        assert!(!SHAPE.missing(1, |m| m >= 2, true, false).is_empty());
    }

    #[test]
    fn a_level_in_the_tail_binds_only_the_tail_and_metadata() {
        assert_eq!(
            SHAPE.missing(9, |_| false, false, false),
            Missing { meta: false, tail: true, levels: vec![] }
        );
        let meta = Shape { meta_size: 4096, ..SHAPE }.missing(30, |_| true, true, false);
        assert_eq!(meta, Missing { meta: true, tail: false, levels: vec![] });
        let no_tail = Shape { levels: 4, tail_first: 4, ..SHAPE }.missing(0, |_| false, false, false);
        assert_eq!(no_tail, Missing { meta: false, tail: false, levels: vec![0, 1, 2, 3] });
    }

    #[test]
    fn a_level_takes_whole_blocks() {
        assert_eq!(level_bytes(1024, 1024, (128, 128), 64 << 10), 64 * (64 << 10));
        assert_eq!(level_bytes(300, 200, (128, 128), 64 << 10), 6 * (64 << 10));
        assert_eq!(level_bytes(0, 0, (128, 128), 64 << 10), 64 << 10);
        assert_eq!(level_bytes(1024, 16, (512, 256), 64 << 10), 2 * (64 << 10));
    }

    fn whole() -> Desc {
        Desc {
            image_type: VK_IMAGE_TYPE_2D,
            array_layers: 1,
            samples: VK_SAMPLE_COUNT_1_BIT,
            is_cube: false,
            depth_stencil: false,
            mip_levels: 4,
            width: 512,
            height: 512,
            usage: 0,
        }
    }
}
