
pub(crate) mod handle_views;
pub(crate) mod indexed;
pub(crate) mod native;
pub(crate) mod slot;
pub(crate) mod top_levels;

use pengvin_shader::HostGfx;

use crate::d3d12x::backend::{
    NativeImageHandle, SamplerDesc, VkCommandBuffer, VkFormat, VkImageView, VkPipelineLayout,
    VkSampler,
};
use crate::d3d12x::textures::ImageViewKey;
use crate::resource::ResourceDesc;
use crate::vk::ffi::VkDescriptorSetLayout;
use crate::vk::host::Descriptors;
use crate::vk::{VkContext, VkError};

#[cfg(test)]
pub(crate) use native::{encode_cbv_vsharp, encode_structured_buffer_vsharp};
pub(crate) use native::{
    encode_buffer_view, encode_gfx10_ssharp, encode_offline_image_tsharp, encode_structure_view,
    read_uav_buffer_range,
};
pub use native::{encode_typed_buffer_vsharp, encode_vertex_buffer_vsharp};
pub(crate) use slot::{RTV_INCREMENT, increment};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    Buffer,
    Tsharp,
    ImageHandle,
}

impl Held {
    pub(crate) fn is_image(self) -> bool {
        self != Self::Buffer
    }
}

#[inline]
pub(crate) fn held(words: &[u32; 8]) -> Held {
    held_by(words, crate::d3d12x::slot_map::heaps_hold_indexed)
}

#[inline]
pub(crate) fn held_by(words: &[u32; 8], indexed: impl FnOnce() -> bool) -> Held {
    if words[3] >> 28 >= 8 {
        Held::Tsharp
    } else if indexed() && indexed::is_image_handle(words) {
        Held::ImageHandle
    } else {
        Held::Buffer
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImageSlotWords {
    pub slot: [u32; 8],
}

pub(crate) fn to_vk_sampler_desc(desc: &SamplerDesc) -> crate::vk::SamplerDesc {
    use crate::vk::ffi::{
        VK_SAMPLER_REDUCTION_MODE_MAX, VK_SAMPLER_REDUCTION_MODE_MIN,
        VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE,
    };
    let vk_addr = |m: u32| match m {
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        _ => 0,
    };
    let vk_cmp = |c: u32| match c {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        6 => 5,
        7 => 6,
        8 => 7,
        _ => 0,
    };
    desc.warn_custom_border();
    let border_color = match desc.border {
        [0.0, 0.0, 0.0, 1.0] => 2,
        [1.0, 1.0, 1.0, 1.0] => 4,
        _ => 0,
    };
    let max_lod = if desc.mip == 0 { desc.min_lod } else { desc.max_lod };
    crate::vk::SamplerDesc {
        // GFX10/CreateSamplerX filter values: 0=point, 1=bilinear, 2=aniso_point, 3=aniso_bilinear.
        mag_filter: u32::from(desc.mag == 1 || desc.mag == 3),
        min_filter: u32::from(desc.min == 1 || desc.min == 3),
        mipmap_mode: u32::from(desc.mip >= 2),
        address_u: vk_addr(desc.address[0]),
        address_v: vk_addr(desc.address[1]),
        address_w: vk_addr(desc.address[2]),
        mip_lod_bias_bits: crate::vk::descriptors::canonical_f32_bits(desc.bias),
        anisotropy_enable: desc.anisotropy > 1 && (desc.mag >= 2 || desc.min >= 2),
        max_anisotropy_bits: crate::vk::descriptors::canonical_f32_bits(
            desc.anisotropy.clamp(1, 16) as f32,
        ),
        compare_enable: desc.compare != 0,
        compare_op: vk_cmp(desc.compare),
        min_lod_bits: crate::vk::descriptors::canonical_f32_bits(desc.min_lod.clamp(0.0, 1000.0)),
        max_lod_bits: crate::vk::descriptors::canonical_f32_bits(max_lod.clamp(0.0, 1000.0)),
        border_color,
        unnormalized_coordinates: desc.unnormalized,
        reduction_mode: match desc.mode {
            1 => VK_SAMPLER_REDUCTION_MODE_MIN,
            2 => VK_SAMPLER_REDUCTION_MODE_MAX,
            _ => VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE,
        },
    }
}

pub(crate) enum DescriptorBackend {
    Native(native::NativeDescriptors),
    Indexed(Box<indexed::IndexedDescriptors>),
}

impl DescriptorBackend {
    pub(crate) fn new(
        ctx: &'static VkContext,
        mode: Descriptors,
        host_gfx: HostGfx,
    ) -> Result<Self, VkError> {
        match mode {
            Descriptors::Native => Ok(Self::Native(native::NativeDescriptors::new(ctx, host_gfx))),
            Descriptors::Indexed => indexed::IndexedDescriptors::new(ctx).map(|i| {
                crate::d3d12x::slot_map::heaps_hold_indexed_handles();
                Self::Indexed(Box::new(i))
            }),
        }
    }

    pub(crate) fn set_layouts(&self) -> &[VkDescriptorSetLayout] {
        match self {
            Self::Native(native) => native.set_layouts(),
            Self::Indexed(indexed) => indexed.set_layouts(),
        }
    }

    pub(crate) fn layout_description(&self) -> Vec<u8> {
        match self {
            Self::Native(_) => b"native: no set layouts".to_vec(),
            Self::Indexed(indexed) => indexed.layout_description(),
        }
    }

    #[inline]
    pub(crate) fn bind(
        &self,
        cmd: VkCommandBuffer,
        bind_point: u32,
        pipeline_layout: VkPipelineLayout,
    ) {
        match self {
            Self::Native(_) => {}
            Self::Indexed(indexed) => indexed.bind(cmd, bind_point, pipeline_layout),
        }
    }

    #[inline]
    pub(crate) fn atomic_uav_key(&self, key: ImageViewKey) -> Option<ImageViewKey> {
        match self {
            Self::Native(_) => None,
            Self::Indexed(_) => indexed::atomic_uav_key(key),
        }
    }

    pub(crate) fn zero_image_slot(
        &self,
        res: &ResourceDesc,
        key: ImageViewKey,
    ) -> Option<ImageSlotWords> {
        match self {
            Self::Native(native) => native.zero_image_slot(res, key),
            Self::Indexed(_) => None,
        }
    }

    pub(crate) fn sampled_image_slot(
        &self,
        view: VkImageView,
        key: ImageViewKey,
        vk_format: VkFormat,
        samples: u32,
    ) -> Option<ImageSlotWords> {
        match self {
            Self::Native(native) => native.sampled_image_slot(view, key, vk_format, samples),
            Self::Indexed(indexed) => indexed.sampled_image_slot(view, key, vk_format, samples),
        }
    }

    pub(crate) fn storage_image_slot(
        &self,
        view: VkImageView,
        atomic_view: Option<VkImageView>,
        key: ImageViewKey,
        vk_format: VkFormat,
        samples: u32,
    ) -> Option<ImageSlotWords> {
        match self {
            Self::Native(native) => {
                native.storage_image_slot(view, atomic_view, key, vk_format, samples)
            }
            Self::Indexed(indexed) => {
                indexed.storage_image_slot(view, atomic_view, key, vk_format, samples)
            }
        }
    }

    pub(crate) fn sampler_slot(
        &self,
        desc: &SamplerDesc,
        fallback_ssharp: [u32; 4],
    ) -> (VkSampler, [u32; 4]) {
        match self {
            Self::Native(native) => native.sampler_slot(desc, fallback_ssharp),
            Self::Indexed(indexed) => indexed.sampler_slot(desc),
        }
    }

    pub(crate) fn literal_sampler_slot(&self, ssharp: [u32; 4], compare: bool) -> Option<u32> {
        match self {
            Self::Native(_) => None,
            Self::Indexed(indexed) => Some(indexed.intern_literal_sampler(ssharp, compare)),
        }
    }

    #[inline]
    pub(crate) fn unregister_image_view(&self, view: VkImageView) {
        match self {
            Self::Native(_) => {}
            Self::Indexed(indexed) => indexed.unregister_image_view(view),
        }
    }

    pub(crate) fn resolve_uav_clear_image(
        &self,
        address: u64,
        primary: NativeImageHandle,
        cpu_handle: u64,
    ) -> NativeImageHandle {
        match self {
            Self::Native(native) => native.resolve_uav_clear_image(address, primary, cpu_handle),
            Self::Indexed(indexed) => indexed.resolve_uav_clear_image(address, primary, cpu_handle),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_shader::indexed_abi::{
        NUM_F32, NUM_U32, SDIM_2D, SDIM_CUBE_ARRAY, encode_image_handle, encode_sampler_handle,
    };

    #[test]
    fn heap_words_are_classed_by_what_they_are_on_either_host() {
        let pad = |w: [u32; 4]| [w[0], w[1], w[2], w[3], 0, 0, 0, 0];
        let tsharp = [0x0012_3456, 0, 0, 0x9000_0000, 0, 0, 0, 0];
        let cbv = pad(encode_cbv_vsharp(0x0001_2345_6780, 256));
        let structured = pad(encode_structured_buffer_vsharp(0x0001_2345_6780, 64, 16));
        let srv = encode_image_handle(SDIM_CUBE_ARRAY, NUM_F32, false, true, 7, 0, 0);
        let uav = encode_image_handle(SDIM_2D, NUM_U32, true, false, 0, 9, 11);
        let sampler = pad(encode_sampler_handle(1024));

        let unasked = || -> bool { panic!("a T# is classed without asking") };
        assert_eq!(held_by(&tsharp, unasked), Held::Tsharp);
        for indexed in [false, true] {
            assert_eq!(held_by(&cbv, || indexed), Held::Buffer);
            assert_eq!(held_by(&structured, || indexed), Held::Buffer);
            assert_eq!(held_by(&sampler, || indexed), Held::Buffer);
            assert!(!held_by(&sampler, || indexed).is_image());
        }
        assert_eq!(held_by(&srv, || true), Held::ImageHandle);
        assert_eq!(held_by(&uav, || true), Held::ImageHandle);
        assert!(held_by(&uav, || true).is_image());
        assert_eq!(held_by(&srv, || false), Held::Buffer);
        assert_eq!(held_by(&uav, || false), Held::Buffer);
    }

    #[test]
    fn to_vk_sampler_desc_maps_address_compare_border_and_clamps_lod() {
        let d = SamplerDesc {
            mag: 1,
            min: 0,
            mip: 2,
            z: 0,
            mode: 0,
            address: [2, 3, 4],
            min_lod: -5.0,
            max_lod: 5000.0,
            bias: -0.0,
            bias_secondary: 0.0,
            anisotropy: 32,
            compare: 5,
            border: [1.0, 1.0, 1.0, 1.0],
            unnormalized: true,
            truncate: false,
            cube_wrap: true,
            aniso_override: true,
            perf_mip: None,
            perf_z: 0,
        };
        let vk = to_vk_sampler_desc(&d);
        assert_eq!(vk.mag_filter, 1);
        assert_eq!(vk.min_filter, 0);
        assert_eq!(vk.mipmap_mode, 1);
        assert_eq!((vk.address_u, vk.address_v, vk.address_w), (1, 2, 3));
        assert_eq!(vk.mip_lod_bias_bits, 0.0f32.to_bits());
        assert!(!vk.anisotropy_enable);
        assert_eq!(vk.max_anisotropy_bits, 16.0f32.to_bits());
        assert!(vk.compare_enable);
        assert_eq!(vk.compare_op, 4);
        assert_eq!(vk.min_lod_bits, 0.0f32.to_bits());
        assert_eq!(vk.max_lod_bits, 1000.0f32.to_bits());
        assert_eq!(vk.border_color, 4);
        assert!(vk.unnormalized_coordinates);
    }
}
