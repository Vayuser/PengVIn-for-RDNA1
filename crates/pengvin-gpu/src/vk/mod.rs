
pub(crate) mod anti_lag;
pub mod arena;
pub mod compose;
pub mod context;
pub mod descriptors;
pub mod dlssg;
pub(crate) mod directory;
pub mod feed;
pub mod ffi;
pub(crate) mod frame_pacer;
pub mod framegen;
pub mod harness;
pub mod hdr_surface;
pub mod hdr_settings;
pub mod host;
pub mod image;
mod layout;
pub mod memory;
pub mod probe;
pub mod provider;
mod sparse_image;
pub mod retile;
pub(crate) mod shown;
mod smem_shadow;
pub mod swapchain;
pub mod texture_heap;

#[cfg(test)]
mod instructions;
#[cfg(test)]
mod merged;
#[cfg(test)]
mod ngx;
#[cfg(test)]
mod tests;

use std::fmt;

pub use context::{VkBufferAlloc, VkContext, VkExtensions, VkQueueHandle};
pub use descriptors::{DescriptorExtractor, SamplerDesc};
pub use ffi::VkResult;
pub use hdr_settings::{HdrSettings, settings as hdr_settings};
pub use hdr_surface::probe_hdr10_surface;
pub use image::{
    FormatInfo, FormatSupport, NativeImage, NativeImageDesc, SharedMemoryHeap, dxgi_format_info,
    dxgi_format_info_for, dxgi_to_vk_format, dxgi_to_vk_format_for,
};
pub use retile::{
    ElementSize, GpuRetiler, RetileDim, RetileParams, cmd_transition_image, extract_flips_table,
    generate_retile_spirv,
};
pub use compose::{Composer, Plane};
pub use swapchain::SwapchainPresenter;

use std::sync::OnceLock;

static PHYSICAL_DEVICE: OnceLock<fn(u32, u32, &str)> = OnceLock::new();

/// Reports the physical device the backend opens, for the benchmark to name the card the title ran on.
pub fn on_physical_device_selected(report: fn(u32, u32, &str)) {
    let _ = PHYSICAL_DEVICE.set(report);
}

pub(crate) fn report_physical_device(vendor: u32, device: u32, name: &str) {
    if let Some(report) = PHYSICAL_DEVICE.get() {
        report(vendor, device, name);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VkError {
    Loader(String),
    Vulkan(&'static str, VkResult),
    Unsupported(String),
    InvalidArgument(String),
}

impl VkError {
    #[inline]
    pub fn check(op: &'static str, result: VkResult) -> Result<(), Self> {
        if result == ffi::VK_SUCCESS {
            Ok(())
        } else {
            Err(Self::Vulkan(op, result))
        }
    }
}

impl fmt::Display for VkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loader(msg) => write!(f, "Vulkan loader error: {msg}"),
            Self::Vulkan(op, code) => write!(f, "{op} failed with VkResult({code})"),
            Self::Unsupported(msg) => write!(f, "Vulkan unsupported: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "Vulkan invalid argument: {msg}"),
        }
    }
}

impl std::error::Error for VkError {}

impl VkContext {
    #[inline]
    pub fn sampled_image_tsharp(
        &self,
        view: ffi::VkImageView,
        layout: ffi::VkImageLayout,
    ) -> [u32; 8] {
        self.descriptors().sampled_image_tsharp(view, layout)
    }

    #[inline]
    pub fn storage_image_tsharp(
        &self,
        view: ffi::VkImageView,
        layout: ffi::VkImageLayout,
    ) -> [u32; 8] {
        self.descriptors().storage_image_tsharp(view, layout)
    }

    #[inline]
    pub fn texel_buffer_tsharp(
        &self,
        va: u64,
        size: u64,
        format: ffi::VkFormat,
        is_storage: bool,
    ) -> [u32; 8] {
        self.descriptors()
            .texel_buffer_tsharp(va, size, format, is_storage)
    }

    #[inline]
    pub fn sampler_ssharp(&self, info: &SamplerDesc) -> Result<(ffi::VkSampler, [u32; 4]), VkError> {
        self.descriptors().sampler_ssharp(info)
    }
}
