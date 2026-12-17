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

/// Premultiplied RGBA at `opacity`, times each pixel's own alpha where the canvas has one. On a panel that
/// tells its background apart (`Canvas::surface`), the background's share of a pixel is also times `background`.
pub(super) fn plane_pixels(
    canvas: &super::paint::Canvas,
    opacity: u8,
    background: u8,
    alpha: Option<&[u8]>,
) -> Vec<[u8; 4]> {
    let scaled = |component: u8, by: u8| ((u16::from(component) * u16::from(by) + 127) / 255) as u8;
    let surface = canvas.surface.as_deref();
    canvas.pixels.iter().enumerate().map(|(at, &[r, g, b])| {
        let mut a = alpha.map_or(opacity, |alpha| scaled(alpha[at], opacity));
        if let Some(surface) = surface {
            // The drawn share stays, the background's share is cut by `background`.
            a = scaled(a, 255 - scaled(surface[at], 255 - background));
        }
        [scaled(r, a), scaled(g, a), scaled(b, a), a]
    }).collect()
}

/// The stretches of each row an `alpha` draws at least half of, for a copy onto the picture, which cannot
/// blend: the rest of the picture is left as it is.
pub(super) fn drawn_runs(alpha: &[u8], width: usize) -> Vec<super::Run> {
    let mut runs = Vec::new();
    for (y, row) in alpha.chunks_exact(width).enumerate() {
        let mut x = 0;
        while x < width {
            if row[x] < 128 {
                x += 1;
                continue;
            }
            let start = x;
            while x < width && row[x] >= 128 {
                x += 1;
            }
            runs.push(super::Run { x: start as u32, y: y as u32, width: (x - start) as u32 });
        }
    }
    runs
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
    fn a_pixel_alpha_scales_the_opacity_and_the_runs_skip_what_it_leaves_out() {
        let atlas = super::super::font::atlas_for_rows(1080);
        let canvas = super::super::paint::Canvas::new(4, 2, super::super::paint::Colour(200, 100, 50, 255), atlas);
        let alpha = [0, 255, 255, 64, 128, 0, 0, 255];
        let pixels = plane_pixels(&canvas, 128, 255, Some(&alpha));
        let cases = [
            ("a pixel the alpha leaves out is transparent", 0, [0, 0, 0, 0]),
            ("a drawn pixel takes the opacity", 1, [100, 50, 25, 128]),
            ("a quarter-drawn pixel takes a quarter of it", 3, [25, 13, 6, 32]),
        ];
        for (name, at, want) in cases {
            assert_eq!(pixels[at], want, "case {name}");
        }
        assert_eq!(plane_pixels(&canvas, 128, 255, None)[0], [100, 50, 25, 128], "no alpha: the opacity alone");
        let runs = drawn_runs(&alpha, 4);
        let run = |x, y, width| super::super::Run { x, y, width };
        assert_eq!(runs, [run(1, 0, 2), run(0, 1, 1), run(3, 1, 1)]);
    }

    #[test]
    fn the_background_opacity_cuts_only_the_background_share_of_each_pixel() {
        use super::super::paint::{Canvas, Colour};
        // Arrange: a 4 x 1 panel of grey ground; a white bar over pixel 1, a half-covering one over pixel 2, and a
        // well filled over the bar at pixel 3, which makes it background again.
        let atlas = super::super::font::atlas_for_rows(1080);
        let mut canvas = Canvas::panel(4, 1, Colour(100, 100, 100, 255), atlas);
        canvas.rect(1, 0, 1, 1, Colour(255, 255, 255, 255));
        canvas.rect(2, 0, 1, 1, Colour(255, 255, 255, 128));
        canvas.rect(3, 0, 1, 1, Colour(255, 255, 255, 255));
        canvas.fill(3, 0, 1, 1, Colour(10, 10, 10, 255));
        let cases = [
            ("the ground at background 0 is see-through", 255, 0, 0, 0),
            ("a drawn pixel at background 0 keeps the opacity", 255, 0, 1, 255),
            ("a half-drawn pixel at background 0 keeps half of it", 255, 0, 2, 128),
            ("a well filled over a drawing is background", 255, 0, 3, 0),
            ("the ground at background 0.5 takes half the opacity", 200, 128, 0, 100),
            ("a drawn pixel at background 0.5 keeps the whole opacity", 200, 128, 1, 200),
            ("background 1 leaves the ground at the opacity", 200, 255, 0, 200),
        ];
        for (name, opacity, background, at, want) in cases {
            // Act
            let pixels = plane_pixels(&canvas, opacity, background, None);
            // Assert
            assert_eq!(pixels[at][3], want, "case {name}");
        }
    }

    #[test]
    fn no_encoder_for_a_format_it_does_not_know() {
        assert!(encoder(0, false).is_none());
    }
}
