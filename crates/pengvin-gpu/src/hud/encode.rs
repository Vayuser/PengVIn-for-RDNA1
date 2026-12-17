//! The panel's sRGB pixels as the swapchain image's own.

use crate::vk::ffi::{
    VK_FORMAT_A2B10G10R10_UNORM_PACK32, VK_FORMAT_A2R10G10B10_UNORM_PACK32, VK_FORMAT_B8G8R8A8_SRGB,
    VK_FORMAT_B8G8R8A8_UNORM, VK_FORMAT_R8G8B8A8_SRGB, VK_FORMAT_R8G8B8A8_UNORM, VkFormat,
};

/// What white is drawn at on an HDR10 picture, in nits (BT.2408's reference white).
const UI_WHITE_NITS: f32 = 203.0;

/// A texel's four bytes for each sRGB colour; `None` for a format the HUD is not drawn on.
pub(crate) fn encoder(format: VkFormat, pq: bool) -> Option<fn([u8; 3]) -> u32> {
    match (format, pq) {
        (VK_FORMAT_B8G8R8A8_UNORM | VK_FORMAT_B8G8R8A8_SRGB, false) => {
            Some(|[r, g, b]| u32::from_le_bytes([b, g, r, 255]))
        }
        (VK_FORMAT_R8G8B8A8_UNORM | VK_FORMAT_R8G8B8A8_SRGB, false) => {
            Some(|[r, g, b]| u32::from_le_bytes([r, g, b, 255]))
        }
        (VK_FORMAT_A2B10G10R10_UNORM_PACK32, false) => Some(|c| pack10(c.map(widen), false)),
        (VK_FORMAT_A2R10G10B10_UNORM_PACK32, false) => Some(|c| pack10(c.map(widen), true)),
        (VK_FORMAT_A2B10G10R10_UNORM_PACK32, true) => Some(|c| pack10(pq10(c), false)),
        (VK_FORMAT_A2R10G10B10_UNORM_PACK32, true) => Some(|c| pack10(pq10(c), true)),
        _ => None,
    }
}

fn widen(c: u8) -> u32 {
    (u32::from(c) * 1023 + 127) / 255
}

fn pack10([r, g, b]: [u32; 3], blue_low: bool) -> u32 {
    let (low, high) = if blue_low { (b, r) } else { (r, b) };
    3 << 30 | high << 20 | g << 10 | low
}

/// sRGB (BT.709) to 10-bit ST 2084 with BT.2020 primaries.
fn pq10(c: [u8; 3]) -> [u32; 3] {
    let [r, g, b] = c.map(|v| {
        let v = f32::from(v) / 255.0;
        if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    });
    [
        0.627_404 * r + 0.329_283 * g + 0.043_313 * b,
        0.069_097 * r + 0.919_540 * g + 0.011_362 * b,
        0.016_391 * r + 0.088_013 * g + 0.895_595 * b,
    ]
    .map(|linear| {
        let y = (linear * UI_WHITE_NITS / 10_000.0).powf(0.159_301_76);
        let e = ((0.835_937_5 + 18.851_563 * y) / (1.0 + 18.687_5 * y)).powf(78.843_75);
        (e * 1023.0).round() as u32
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_bit_formats_put_the_channels_where_the_format_names_them() {
        let bgra = encoder(VK_FORMAT_B8G8R8A8_UNORM, false).unwrap();
        assert_eq!(bgra([1, 2, 3]).to_le_bytes(), [3, 2, 1, 255]);
        let rgba = encoder(VK_FORMAT_R8G8B8A8_UNORM, false).unwrap();
        assert_eq!(rgba([1, 2, 3]).to_le_bytes(), [1, 2, 3, 255]);
    }

    #[test]
    fn ui_white_on_hdr10_is_203_nits() {
        let white = encoder(VK_FORMAT_A2B10G10R10_UNORM_PACK32, true).unwrap()([255; 3]);
        // ST 2084 of 203 nits is 0.5807.
        assert_eq!([white & 0x3ff, white >> 10 & 0x3ff, white >> 20 & 0x3ff], [594; 3]);
    }

    #[test]
    fn no_encoder_for_a_format_it_does_not_know() {
        assert!(encoder(0, false).is_none());
    }
}
