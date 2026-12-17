use std::sync::Arc;

use super::HandleView;
use super::seam::{Card, Gone, HandleViews};
use crate::d3d12x::backend::d3d12_swizzle_to_vk;
use crate::d3d12x::descriptors::ImageSlotWords;
use crate::d3d12x::descriptors::indexed::IndexedDescriptors;
use crate::d3d12x::host_textures::{HostTexture, PreparedView};
use crate::d3d12x::host_textures::send::ShowSeam;
use crate::d3d12x::textures::{ImageViewKey, view_mapping};
use crate::vk::context::VkContext;
use crate::vk::ffi::*;
use crate::vk::image::{NativeImage, dxgi_format_info, view_format, view_usage};

pub(crate) struct CardViews {
    ctx: &'static VkContext,
    set_0: &'static IndexedDescriptors,
}

impl CardViews {
    pub(crate) fn new(ctx: &'static VkContext, set_0: &'static IndexedDescriptors) -> Self {
        Self { ctx, set_0 }
    }
}

impl Card for CardViews {
    type Texture = HostTexture;
    type View = VkImageView;

    fn levels(&self, texture: &HostTexture) -> u32 {
        texture.desc().mip_levels.max(1)
    }

    fn make(&self, texture: &HostTexture, key: &ImageViewKey) -> Option<VkImageView> {
        texture
            .take_ready(key)
            .map(|ready| ready.view)
            .or_else(|| sampled_view(self.ctx, texture.image()?, key))
    }

    fn make_ready(&self, texture: &HostTexture, keys: &[ImageViewKey]) {
        texture.make_ready(keys, |image, key| {
            sampled_view(self.ctx, image, key).map(|view| PreparedView { view, words: None })
        });
    }

    fn unused_ready(&self, texture: &HostTexture) -> Vec<VkImageView> {
        texture.unused_ready().into_iter().map(|ready| ready.view).collect()
    }

    fn placeholder(&self, key: &ImageViewKey) -> Option<VkImageView> {
        let format = dxgi_format_info(key.dxgi_format).map_or(0, |f| f.vk_format as u32);
        self.set_0.placeholder(*key, format, 1)
    }

    fn words(
        &self,
        host: VkImageView,
        _: Option<&Arc<HostTexture>>,
        view: &HandleView,
        _: u64,
    ) -> Option<ImageSlotWords> {
        let format = dxgi_format_info(view.key.dxgi_format).map_or(0, |f| f.vk_format as u32);
        self.set_0
            .sampled_image_slot(host, view.key, format, view.desc.sample_count.max(1))
    }

    fn store(
        &self,
        at: u64,
        _: &HandleView,
        _: Option<&Arc<HostTexture>>,
        words: &[u32; 8],
        mut store: &mut dyn FnMut(),
    ) {
        store_words(words, || crate::d3d12x::slot_map::cleared(at, &mut store));
    }

    fn repoint(
        &self,
        _: u64,
        old: VkImageView,
        new: VkImageView,
        _: Option<&Arc<HostTexture>>,
        _: &Arc<HostTexture>,
    ) -> usize {
        self.set_0.repoint(old, new)
    }

    fn unregister(&self, _: u64, view: VkImageView) {
        self.set_0.unregister_image_view(view);
    }

    fn destroy(&self, view: VkImageView) {
        // SAFETY: a view made here, which holds no slot of set 0 and no list reads any more.
        unsafe { (self.ctx.dev.destroy_image_view)(self.ctx.device, view, std::ptr::null()) };
    }
}

impl HandleViews<CardViews> {
    pub(crate) fn after_lists(card: CardViews) -> Self {
        Self::new(card, retire_after_open_lists)
    }
}

pub(super) fn retire_after_open_lists<C: Card>(gone: Gone<C>) {
    crate::d3d12x::sync::retire_since(gone, crate::d3d12x::sync::now())
}

pub(crate) fn store_words(words: &[u32; 8], clear_and_store: impl FnOnce()) {
    crate::d3d12x::release_slots::unrecord(words);
    clear_and_store();
}

impl<C: Card<Texture = HostTexture>> ShowSeam for &HandleViews<C> {
    fn shows(
        &mut self,
        handle: u64,
        first: u32,
        texture: &Arc<HostTexture>,
        order: u64,
        pending: bool,
    ) {
        self.show(handle, first, texture, order, pending);
    }
}

pub(super) fn sampled_view(
    ctx: &'static VkContext,
    image: &NativeImage,
    key: &ImageViewKey,
) -> Option<VkImageView> {
    let stencil = key.is_stencil();
    let (format, aspect) = view_format(&image.format_info, key.dxgi_format, false, stencil);
    if !image.allows_view_format(format) {
        return None;
    }
    let mips = image.desc.mip_levels.max(1);
    let layers = if image.desc.image_type == VK_IMAGE_TYPE_3D {
        1
    } else {
        image.desc.array_layers.max(1)
    };
    let base_mip = key.base_mip.min(mips - 1);
    let base_layer = key.base_layer.min(layers - 1);
    let mut layer_count = key.layer_count.max(1).min(layers - base_layer);
    match key.view_type {
        VK_IMAGE_VIEW_TYPE_CUBE => layer_count = 6,
        VK_IMAGE_VIEW_TYPE_CUBE_ARRAY => layer_count = layer_count / 6 * 6,
        _ => {}
    }
    if layer_count == 0 || base_layer + layer_count > layers {
        return None;
    }
    let swizzle = d3d12_swizzle_to_vk(view_mapping(&image.format_info, key, false, stencil));
    let components = VkComponentMapping {
        r: swizzle.r,
        g: swizzle.g,
        b: swizzle.b,
        a: swizzle.a,
    };
    let min_lod = f32::from_bits(key.min_lod);
    let clamp = VkImageViewMinLodCreateInfoEXT {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_MIN_LOD_CREATE_INFO_EXT,
        pNext: std::ptr::null(),
        minLod: min_lod,
    };
    let clamped = min_lod > 0.0 && ctx.extensions.image_view_min_lod;
    let usage = VkImageViewUsageCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_USAGE_CREATE_INFO,
        pNext: if clamped {
            (&raw const clamp).cast()
        } else {
            std::ptr::null()
        },
        usage: view_usage(ctx, format, VK_IMAGE_USAGE_SAMPLED_BIT, image.linear),
    };
    let info = VkImageViewCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        pNext: (&raw const usage).cast(),
        flags: 0,
        image: image.image,
        viewType: key.view_type,
        format,
        components,
        subresourceRange: VkImageSubresourceRange {
            aspectMask: aspect,
            baseMipLevel: base_mip,
            levelCount: key.mip_count.max(1).min(mips - base_mip),
            baseArrayLayer: base_layer,
            layerCount: layer_count,
        },
    };
    let mut view = VK_NULL_HANDLE;
    // SAFETY: a view of a live image, of levels and layers inside it.
    let res =
        unsafe { (ctx.dev.create_image_view)(ctx.device, &info, std::ptr::null(), &mut view) };
    (res == VK_SUCCESS && view != VK_NULL_HANDLE).then_some(view)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::*;
    use crate::d3d12x::streamed_textures::handles::HANDLE;
    use crate::d3d12x::sync;

    #[derive(Default)]
    struct Numbered<const S: u8> {
        next: AtomicU64,
    }

    impl<const S: u8> Card for Numbered<S> {
        type Texture = u32;
        type View = u64;

        fn levels(&self, _: &u32) -> u32 {
            1
        }

        fn make(&self, _: &u32, _: &ImageViewKey) -> Option<u64> {
            Some(self.next.fetch_add(1, Relaxed) + 1)
        }

        fn placeholder(&self, _: &ImageViewKey) -> Option<u64> {
            Some(self.next.fetch_add(1, Relaxed) + 1)
        }

        fn words(
            &self,
            _: u64,
            _: Option<&Arc<u32>>,
            _: &HandleView,
            _: u64,
        ) -> Option<ImageSlotWords> {
            None
        }

        fn store(
            &self,
            _: u64,
            _: &HandleView,
            _: Option<&Arc<u32>>,
            _: &[u32; 8],
            store: &mut dyn FnMut(),
        ) {
            store();
        }

        fn repoint(&self, _: u64, _: u64, _: u64, _: Option<&Arc<u32>>, _: &Arc<u32>) -> usize {
            1
        }

        fn unregister(&self, _: u64, _: u64) {}

        fn destroy(&self, _: u64) {}
    }

    fn view(handle: u64) -> HandleView {
        HandleView {
            handle,
            key: ImageViewKey {
                dxgi_format: 28,
                view_type: VK_IMAGE_VIEW_TYPE_2D,
                base_mip: 0,
                mip_count: 1,
                base_layer: 0,
                layer_count: 1,
                swizzle_mapping: 0x1688,
                usage: VK_IMAGE_USAGE_SAMPLED_BIT,
                min_lod: 0,
                plane_slice: 0,
            },
            levels: 1,
            // SAFETY: a description of integers only, all 0.
            desc: unsafe { std::mem::zeroed() },
        }
    }

    #[test]
    fn a_list_closed_and_kept_holds_back_nothing_let_go_after_it() {
        let views = HandleViews::new(Numbered::<1>::default(), retire_after_open_lists);
        let kept: VkCommandBuffer = 0xD126_0601;
        sync::opened(kept);
        sync::closed(kept);
        let h = HANDLE | 1 << 24 | 0x601;
        views.open(h);
        views.view(&view(h)).expect("a placeholder");
        for n in 1..=3 {
            views.show(h, 0, &Arc::new(n), u64::from(n), false);
        }
        views.release(h);
        let waits = sync::waits_on::<Gone<Numbered<1>>>(&[kept]);
        sync::discarded(&[kept]);
        assert!(
            waits.len() <= 4,
            "three shows and a release let go four times: {waits:?}"
        );
        assert!(
            waits.iter().all(|&w| !w),
            "the kept list holds back what was let go after it closed: {waits:?}"
        );
    }

    #[test]
    fn what_is_let_go_waits_for_a_list_open_then_until_it_is_reset() {
        let views = HandleViews::new(Numbered::<2>::default(), retire_after_open_lists);
        let open: VkCommandBuffer = 0xD126_0602;
        let turn = sync::opened(open);
        let h = HANDLE | 1 << 24 | 0x602;
        views.open(h);
        views.view(&view(h)).expect("a placeholder");
        views.show(h, 0, &Arc::new(1), 1, false);
        views.release(h);
        let waits = || sync::waits_on::<Gone<Numbered<2>>>(&[open]);
        assert_eq!(
            waits(),
            [true, true],
            "the show's and the release's, while it records"
        );
        sync::closed(open);
        assert_eq!(waits(), [true, true], "closed after them");
        let later: VkCommandBuffer = 0xD126_0603;
        sync::opened(later);
        sync::closed(later);
        assert_eq!(
            sync::waits_on::<Gone<Numbered<2>>>(&[later]),
            [false, false],
            "a list opened after them"
        );
        sync::abandoned(open, turn);
        sync::discarded(&[later]);
        assert!(waits().iter().all(|&w| !w), "reset: {:?}", waits());
    }
}
