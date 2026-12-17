
pub(crate) mod card;
pub(crate) mod native;
#[cfg(test)]
mod card_tests;
pub(crate) mod seam;

use crate::d3d12x::streamed_textures::handles::{HANDLE, is_handle, parts};
use crate::d3d12x::textures::ImageViewKey;
use crate::d3d12x::views;
use crate::resource::ResourceDesc;

pub(crate) const TITLE_SPACE: u64 = 1 << 37;

const _: () = assert!(HANDLE >= TITLE_SPACE && HANDLE.is_power_of_two());

const BUFFER: u32 = 1;

#[derive(Clone, Copy, Debug)]
pub(crate) struct HandleView {
    pub handle: u64,
    pub key: ImageViewKey,
    #[cfg(test)]
    pub levels: u32,
    pub desc: ResourceDesc,
}

impl HandleView {
    #[cfg(test)]
    pub(crate) fn shows(&self) -> (u32, u32) {
        (
            self.key.base_mip,
            self.key.base_mip.saturating_add(self.key.mip_count),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    Shape,
    Buffer,
    Storage,
    Samples,
    Levels,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Decoded {
    Address,
    Handle(HandleView),
    Refused(Refused),
}

#[cfg(test)]
pub(crate) fn names_handle(view: &[u32; 16]) -> bool {
    is_handle(u64::from(view[10]) | u64::from(view[11]) << 32)
}

pub(crate) fn decode(resource: &[u32; 14], view: &[u32; 16], uav: bool) -> Decoded {
    if !is_handle(u64::from(view[10]) | u64::from(view[11]) << 32) {
        return Decoded::Address;
    }
    let (address, desc, words) = views::placed_parts(resource, view);
    match parts(address) {
        Some((_, generation)) if generation != 0 => {}
        _ => return Decoded::Refused(Refused::Shape),
    }
    if desc.dimension == BUFFER {
        return Decoded::Refused(Refused::Buffer);
    }
    if uav {
        return Decoded::Refused(Refused::Storage);
    }
    if desc.sample_count != 1 {
        return Decoded::Refused(Refused::Samples);
    }
    let levels = views::total_mips(&desc);
    match views::build_image_view_key(&desc, Some(&words), false) {
        Some(key) if key.base_mip < levels => Decoded::Handle(HandleView {
            handle: address,
            key,
            #[cfg(test)]
            levels,
            desc,
        }),
        _ => Decoded::Refused(Refused::Levels),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d3d12x::streamed_textures::handles::RECORD_BITS;

    fn texture(format: u32, width: u32, height: u32, layers: u16, levels: u16) -> [u32; 14] {
        let desc = ResourceDesc {
            dimension: 3,
            alignment: 0x1_0000,
            width: u64::from(width),
            height,
            depth_or_array_size: layers,
            mip_levels: levels,
            format,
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

    fn record(words: &[u32], address: u64) -> [u32; 16] {
        let mut out = [0u32; 16];
        out[..words.len()].copy_from_slice(words);
        out[10] = address as u32;
        out[11] = (address >> 32) as u32;
        out[15] = 3;
        out
    }

    fn view_2d(first: u32, count: u32, clamp: f32, address: u64) -> [u32; 16] {
        record(
            &[71, 4, 0x1688, 0, first, count, 0, clamp.to_bits()],
            address,
        )
    }

    fn handle(index: u32, generation: u16) -> u64 {
        HANDLE | u64::from(generation) << 24 | u64::from(index)
    }

    fn handle_view(decoded: Decoded) -> HandleView {
        match decoded {
            Decoded::Handle(v) => v,
            other => panic!("not a view of a handle: {other:?}"),
        }
    }

    #[test]
    fn every_title_address_is_an_address() {
        let tex = texture(71, 2048, 2048, 1, 12);
        for address in [
            0,
            0x1000,
            0x12_3456_7000,
            TITLE_SPACE - 0x1_0000,
            TITLE_SPACE - 1,
        ] {
            assert!(matches!(
                decode(&tex, &view_2d(0, u32::MAX, 0.0, address), false),
                Decoded::Address
            ));
            assert!(!names_handle(&view_2d(0, u32::MAX, 0.0, address)));
        }
        assert!(TITLE_SPACE.leading_zeros() > HANDLE.leading_zeros());
        assert!(names_handle(&view_2d(0, 0, 0.0, HANDLE)));
    }

    #[test]
    fn a_resident_view_names_the_handle_and_its_levels_from_the_first_resident() {
        let tex = texture(71, 2048, 2048, 1, 12);
        let h = handle(7, 3);
        let v = handle_view(decode(&tex, &view_2d(4, u32::MAX, 0.0, h), false));
        assert_eq!((v.handle, v.levels, v.shows()), (h, 12, (4, 12)));
        assert_eq!(
            (v.key.dxgi_format, v.key.view_type, v.key.min_lod),
            (71, 1, 0)
        );
        assert_eq!((v.key.base_layer, v.key.layer_count), (0, 1));
        assert!(names_handle(&view_2d(4, u32::MAX, 0.0, h)));
        let v = handle_view(decode(&tex, &view_2d(11, u32::MAX, 0.0, h), false));
        assert_eq!(v.shows(), (11, 12));
    }

    #[test]
    fn a_view_of_some_levels_names_them() {
        let tex = texture(28, 256, 256, 1, 9);
        let h = handle(0, 1);
        assert_eq!(
            handle_view(decode(&tex, &view_2d(2, 4, 0.0, h), false)).shows(),
            (2, 6)
        );
        assert_eq!(
            handle_view(decode(&tex, &view_2d(6, 40, 0.0, h), false)).shows(),
            (6, 9)
        );
        let chain = texture(28, 256, 64, 1, 0);
        let v = handle_view(decode(&chain, &view_2d(1, u32::MAX, 0.0, h), false));
        assert_eq!((v.levels, v.shows()), (9, (1, 9)));
    }

    #[test]
    fn the_clamp_is_in_title_levels_and_only_past_the_first_shown() {
        let tex = texture(71, 1024, 1024, 1, 11);
        let h = handle(1, 1);
        let v = handle_view(decode(&tex, &view_2d(2, u32::MAX, 4.5, h), false));
        assert_eq!((v.shows(), f32::from_bits(v.key.min_lod)), ((2, 11), 4.5));
        let v = handle_view(decode(&tex, &view_2d(5, u32::MAX, 4.5, h), false));
        assert_eq!(
            v.key.min_lod, 0,
            "a clamp below the first level shown clamps nothing"
        );
        // A clamp past the last level shown clamps to it (it does not
        // refuse the view): the key below is the clamped minLOD (S4 fix -
        // returning None here silently nulled whole inputs downstream).
        let v = handle_view(decode(&tex, &view_2d(2, 3, 6.0, h), false));
        assert_eq!(v.shows(), (2, 5));
        assert_eq!(
            f32::from_bits(v.key.min_lod),
            4.0,
            "a clamp past the last level shown clamps to the last level"
        );
    }

    #[test]
    fn cube_and_array_views_keep_their_kind_and_layers() {
        let cube = texture(77, 128, 128, 6, 8);
        let h = handle(9, 2);
        let v = handle_view(decode(
            &cube,
            &record(&[77, 9, 0x1688, 0, 3, 5, 0], h),
            false,
        ));
        assert_eq!(
            (v.key.view_type, v.key.layer_count, v.shows()),
            (3, 6, (3, 8))
        );
        let array = texture(28, 64, 64, 8, 7);
        let v = handle_view(decode(
            &array,
            &record(&[28, 5, 0x1688, 0, 1, u32::MAX, 2, 3, 0, 0], h),
            false,
        ));
        assert_eq!(
            (v.key.view_type, v.key.base_layer, v.key.layer_count),
            (5, 2, 3)
        );
        assert_eq!(v.shows(), (1, 7));
    }

    #[test]
    fn values_of_bit_62_that_are_no_view_of_a_handle_are_refused() {
        let tex = texture(71, 2048, 2048, 1, 12);
        let refused = |words: &[u32; 16], uav| decode(&tex, words, uav).refused();
        for bad in [
            HANDLE | 1 << 63,
            HANDLE | 1 << RECORD_BITS,
            HANDLE | 1 << 61,
        ] {
            assert_eq!(
                refused(&view_2d(0, u32::MAX, 0.0, bad), false),
                Some(Refused::Shape)
            );
        }
        assert_eq!(
            refused(&view_2d(0, u32::MAX, 0.0, handle(5, 0)), false),
            Some(Refused::Shape)
        );
        let h = handle(5, 1);
        assert_eq!(
            refused(&view_2d(0, u32::MAX, 0.0, h), true),
            Some(Refused::Storage)
        );
        assert_eq!(
            refused(&view_2d(12, u32::MAX, 0.0, h), false),
            Some(Refused::Levels)
        );
        let mut buffer = tex;
        buffer[0] = BUFFER;
        assert_eq!(
            decode(&buffer, &view_2d(0, u32::MAX, 0.0, h), false).refused(),
            Some(Refused::Buffer)
        );
    }

    #[test]
    fn a_multisampled_view_of_a_handle_is_refused() {
        let h = handle(2, 1);
        for samples in [0, 2, 4, 8] {
            let mut words = texture(71, 512, 512, 1, 1);
            // SAFETY: 56 bytes of a plain description, read and written back.
            unsafe {
                let at = words.as_mut_ptr().cast::<ResourceDesc>();
                let mut desc = at.read_unaligned();
                desc.sample_count = samples;
                at.write_unaligned(desc);
            }
            let decoded = decode(&words, &view_2d(0, u32::MAX, 0.0, h), false);
            assert!(
                !matches!(decoded, Decoded::Handle(_)),
                "{samples} samples: a streamed texture is never multisampled: {decoded:?}"
            );
            assert_eq!(
                decoded.refused(),
                Some(Refused::Samples),
                "{samples} samples"
            );
        }
    }

    impl Decoded {
        fn refused(self) -> Option<Refused> {
            match self {
                Decoded::Refused(why) => Some(why),
                _ => None,
            }
        }
    }
}
