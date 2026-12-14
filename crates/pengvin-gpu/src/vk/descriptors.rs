
use std::collections::HashMap;
use pengvin_probe::Mutex;

use super::VkError;
use super::ffi::*;

#[inline]
pub fn canonical_f32_bits(v: f32) -> u32 {
    if v == 0.0 {
        0.0f32.to_bits()
    } else if v.is_nan() {
        f32::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SamplerDesc {
    pub mag_filter: u32,
    pub min_filter: u32,
    pub mipmap_mode: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub address_w: u32,
    pub mip_lod_bias_bits: u32,
    pub anisotropy_enable: bool,
    pub max_anisotropy_bits: u32,
    pub compare_enable: bool,
    pub compare_op: u32,
    pub min_lod_bits: u32,
    pub max_lod_bits: u32,
    pub border_color: u32,
    pub unnormalized_coordinates: bool,
    pub reduction_mode: u32,
}

impl Default for SamplerDesc {
    fn default() -> Self {
        Self {
            mag_filter: VK_FILTER_LINEAR,
            min_filter: VK_FILTER_LINEAR,
            mipmap_mode: VK_SAMPLER_MIPMAP_MODE_LINEAR,
            address_u: VK_SAMPLER_ADDRESS_MODE_REPEAT,
            address_v: VK_SAMPLER_ADDRESS_MODE_REPEAT,
            address_w: VK_SAMPLER_ADDRESS_MODE_REPEAT,
            mip_lod_bias_bits: canonical_f32_bits(0.0),
            anisotropy_enable: false,
            max_anisotropy_bits: canonical_f32_bits(1.0),
            compare_enable: false,
            compare_op: VK_COMPARE_OP_NEVER,
            min_lod_bits: canonical_f32_bits(0.0),
            max_lod_bits: canonical_f32_bits(VK_LOD_CLAMP_NONE),
            border_color: VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK,
            unnormalized_coordinates: false,
            reduction_mode: VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE,
        }
    }
}

impl SamplerDesc {
    pub fn with_mip_lod_bias(mut self, bias: f32) -> Self {
        self.mip_lod_bias_bits = canonical_f32_bits(bias);
        self
    }

    pub fn with_anisotropy(mut self, max_anisotropy: f32) -> Self {
        self.anisotropy_enable = max_anisotropy > 1.0;
        self.max_anisotropy_bits = canonical_f32_bits(max_anisotropy.max(1.0));
        self
    }

    pub fn with_lod_range(mut self, min_lod: f32, max_lod: f32) -> Self {
        self.min_lod_bits = canonical_f32_bits(min_lod);
        self.max_lod_bits = canonical_f32_bits(max_lod);
        self
    }

    pub fn to_vk_create_info(&self) -> VkSamplerCreateInfo {
        VkSamplerCreateInfo {
            sType: VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            magFilter: self.mag_filter,
            minFilter: self.min_filter,
            mipmapMode: self.mipmap_mode,
            addressModeU: self.address_u,
            addressModeV: self.address_v,
            addressModeW: self.address_w,
            mipLodBias: f32::from_bits(self.mip_lod_bias_bits),
            anisotropyEnable: if self.anisotropy_enable {
                VK_TRUE
            } else {
                VK_FALSE
            },
            maxAnisotropy: f32::from_bits(self.max_anisotropy_bits),
            compareEnable: if self.compare_enable {
                VK_TRUE
            } else {
                VK_FALSE
            },
            compareOp: self.compare_op,
            minLod: f32::from_bits(self.min_lod_bits),
            maxLod: f32::from_bits(self.max_lod_bits),
            borderColor: self.border_color,
            unnormalizedCoordinates: if self.unnormalized_coordinates {
                VK_TRUE
            } else {
                VK_FALSE
            },
        }
    }
}

pub struct DescriptorExtractor {
    device: VkDevice,
    get_descriptor: Option<PFN_vkGetDescriptorEXT>,
    create_sampler: PFN_vkCreateSampler,
    destroy_sampler: PFN_vkDestroySampler,
    props: VkPhysicalDeviceDescriptorBufferPropertiesEXT,
    samplers: Mutex<HashMap<SamplerDesc, (VkSampler, [u32; 4])>>,
}

// SAFETY: Sampler cache is protected by Mutex; vkGetDescriptorEXT and vkCreateSampler are
// thread-safe per the Vulkan specification.
unsafe impl Send for DescriptorExtractor {}
unsafe impl Sync for DescriptorExtractor {}

impl DescriptorExtractor {
    pub(crate) fn new(
        device: VkDevice,
        get_descriptor: Option<PFN_vkGetDescriptorEXT>,
        create_sampler: PFN_vkCreateSampler,
        destroy_sampler: PFN_vkDestroySampler,
        props: VkPhysicalDeviceDescriptorBufferPropertiesEXT,
    ) -> Self {
        Self {
            device,
            get_descriptor,
            create_sampler,
            destroy_sampler,
            props,
            samplers: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_supported(&self) -> bool {
        self.get_descriptor.is_some()
    }

    pub fn properties(&self) -> &VkPhysicalDeviceDescriptorBufferPropertiesEXT {
        &self.props
    }

    fn extract_words<const N: usize>(
        &self,
        info: &VkDescriptorGetInfoEXT,
        driver_size: usize,
    ) -> [u32; N] {
        let mut out = [0u32; N];
        let Some(get_desc) = self.get_descriptor else {
            return out;
        };
        if driver_size == 0 {
            return out;
        }
        let mut stack_buf = [0u8; 256];
        let mut heap_buf: Vec<u8>;
        let dst_slice: &mut [u8] = if driver_size <= stack_buf.len() {
            &mut stack_buf[..driver_size]
        } else {
            heap_buf = vec![0u8; driver_size];
            &mut heap_buf[..driver_size]
        };

        unsafe {
            get_desc(
                self.device,
                info,
                driver_size,
                dst_slice.as_mut_ptr().cast(),
            );
        }

        let copy_words = (driver_size / 4).min(N);
        for i in 0..copy_words {
            out[i] = u32::from_le_bytes([
                dst_slice[i * 4],
                dst_slice[i * 4 + 1],
                dst_slice[i * 4 + 2],
                dst_slice[i * 4 + 3],
            ]);
        }
        out
    }

    /// When the driver returns a larger descriptor (e.g. 64B with FMASK on RDNA2/3),
    /// truncates to the first 32 bytes (the primary T# without FMASK).
    pub fn sampled_image_tsharp(&self, view: VkImageView, layout: VkImageLayout) -> [u32; 8] {
        let img = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: view,
            imageLayout: layout,
        };
        let info = VkDescriptorGetInfoEXT {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_GET_INFO_EXT,
            pNext: std::ptr::null(),
            r#type: VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
            data: VkDescriptorDataEXT {
                pSampledImage: &img,
            },
        };
        self.extract_words::<8>(&info, self.props.sampledImageDescriptorSize)
    }

    pub fn storage_image_tsharp(&self, view: VkImageView, layout: VkImageLayout) -> [u32; 8] {
        let img = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: view,
            imageLayout: layout,
        };
        let info = VkDescriptorGetInfoEXT {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_GET_INFO_EXT,
            pNext: std::ptr::null(),
            r#type: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
            data: VkDescriptorDataEXT {
                pStorageImage: &img,
            },
        };
        self.extract_words::<8>(&info, self.props.storageImageDescriptorSize)
    }

    pub fn texel_buffer_tsharp(
        &self,
        va: u64,
        size: u64,
        format: VkFormat,
        is_storage: bool,
    ) -> [u32; 8] {
        let addr = VkDescriptorAddressInfoEXT {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_ADDRESS_INFO_EXT,
            pNext: std::ptr::null_mut(),
            address: va,
            range: size,
            format,
        };
        let (desc_type, driver_size, data) = if is_storage {
            (
                VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER,
                self.props.storageTexelBufferDescriptorSize,
                VkDescriptorDataEXT {
                    pStorageTexelBuffer: &addr,
                },
            )
        } else {
            (
                VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER,
                self.props.uniformTexelBufferDescriptorSize,
                VkDescriptorDataEXT {
                    pUniformTexelBuffer: &addr,
                },
            )
        };
        let info = VkDescriptorGetInfoEXT {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_GET_INFO_EXT,
            pNext: std::ptr::null(),
            r#type: desc_type,
            data,
        };
        let words4 = self.extract_words::<4>(&info, driver_size);
        [
            words4[0], words4[1], words4[2], words4[3], 0, 0, 0, 0,
        ]
    }

    pub fn sampler_ssharp(&self, info: &SamplerDesc) -> Result<(VkSampler, [u32; 4]), VkError> {
        {
            let cache = self.samplers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&hit) = cache.get(info) {
                return Ok(hit);
            }
        }

        let reduction = VkSamplerReductionModeCreateInfo {
            sType: VK_STRUCTURE_TYPE_SAMPLER_REDUCTION_MODE_CREATE_INFO,
            pNext: std::ptr::null(),
            reductionMode: info.reduction_mode,
        };
        let mut create_info = info.to_vk_create_info();
        if info.reduction_mode != VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE {
            create_info.pNext = std::ptr::from_ref(&reduction).cast();
        }
        let mut sampler = VK_NULL_HANDLE;
        let res = unsafe {
            (self.create_sampler)(self.device, &create_info, std::ptr::null(), &mut sampler)
        };
        VkError::check("vkCreateSampler", res)?;

        let get_info = VkDescriptorGetInfoEXT {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_GET_INFO_EXT,
            pNext: std::ptr::null(),
            r#type: VK_DESCRIPTOR_TYPE_SAMPLER,
            data: VkDescriptorDataEXT { pSampler: &sampler },
        };
        let ssharp = self.extract_words::<4>(&get_info, self.props.samplerDescriptorSize);

        let mut cache = self.samplers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&existing) = cache.get(info) {
            drop(cache);
            unsafe { (self.destroy_sampler)(self.device, sampler, std::ptr::null()) };
            return Ok(existing);
        }
        cache.insert(*info, (sampler, ssharp));
        Ok((sampler, ssharp))
    }

    pub(crate) fn destroy_all(&self) {
        let mut cache = self.samplers.lock().unwrap_or_else(|e| e.into_inner());
        for (_, (sampler, _)) in cache.drain() {
            if sampler != VK_NULL_HANDLE {
                unsafe { (self.destroy_sampler)(self.device, sampler, std::ptr::null()) };
            }
        }
    }
}
