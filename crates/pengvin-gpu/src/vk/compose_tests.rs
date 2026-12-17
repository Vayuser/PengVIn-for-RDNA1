use super::super::harness::{Runner, SAMPLED};
use super::super::image::NativeImageDesc;
use super::super::retile::cmd_transition_image;
use super::*;

const W: u32 = 128;
const H: u32 = 72;
const HUD_W: u32 = W * 3 / 2;
const HUD_H: u32 = H * 3 / 2;

fn upload(
    ctx: &'static VkContext,
    runner: &Runner,
    desc: NativeImageDesc,
    data: &[u8],
) -> NativeImage {
    let image = runner.texture(desc, data).unwrap();
    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        cmd_transition_image(
            ctx,
            cmd,
            image.image,
            VK_IMAGE_ASPECT_COLOR_BIT,
            SAMPLED,
            VK_IMAGE_LAYOUT_GENERAL,
            VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT,
            VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
            VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
            VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
        );
        Ok(())
    })
    .unwrap();
    image
}

fn render(
    ctx: &'static VkContext,
    composer: &Composer,
    planes: &[Plane],
    mode: Composition,
    output_dxgi: u32,
) -> Vec<u8> {
    render_with(ctx, composer, output_dxgi, |cmd, output, view, extent| {
        composer.record_composition(
            cmd,
            planes,
            output,
            view,
            extent,
            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            mode,
        );
    })
}

fn target(ctx: &'static VkContext, composer: &Composer, dxgi: u32) -> (NativeImage, VkImageView) {
    let mut desc = NativeImageDesc::tex2d(dxgi, W, H, 1);
    desc.usage |= VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
    let output = NativeImage::create(ctx, desc).unwrap();
    let info = VkImageViewCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        image: output.image,
        viewType: VK_IMAGE_VIEW_TYPE_2D,
        format: composer.format(),
        components: VkComponentMapping::default(),
        subresourceRange: VkImageSubresourceRange {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            baseMipLevel: 0,
            levelCount: 1,
            baseArrayLayer: 0,
            layerCount: 1,
        },
    };
    let mut view = VK_NULL_HANDLE;
    assert_eq!(
        unsafe { (ctx.dev.create_image_view)(ctx.device, &info, std::ptr::null(), &mut view) },
        VK_SUCCESS
    );
    (output, view)
}

/// Runs `record` into a fresh `W`x`H` target, which it leaves in `TRANSFER_SRC_OPTIMAL`, and reads the target back.
fn render_with(
    ctx: &'static VkContext,
    composer: &Composer,
    output_dxgi: u32,
    record: impl FnOnce(VkCommandBuffer, VkImage, VkImageView, VkExtent2D),
) -> Vec<u8> {
    let extent = VkExtent2D { width: W, height: H };
    let (output, view) = target(ctx, composer, output_dxgi);
    let bytes = (extent.width * extent.height * 4) as usize;
    let readback = ctx
        .create_buffer(
            bytes as u64,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            false,
        )
        .unwrap();
    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        record(cmd, output.image, view, extent);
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
            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
            imageExtent: VkExtent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            },
        };
        let copy = VkCopyImageToBufferInfo2 {
            sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
            pNext: std::ptr::null(),
            srcImage: output.image,
            srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            dstBuffer: readback.buffer,
            regionCount: 1,
            pRegions: &region,
        };
        unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
        Ok(())
    })
    .unwrap();
    let data = unsafe { std::slice::from_raw_parts(readback.mapped, bytes) }.to_vec();
    ctx.destroy_buffer_alloc(readback);
    unsafe { (ctx.dev.destroy_image_view)(ctx.device, view, std::ptr::null()) };
    data
}

fn pixel(bytes: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = ((y * W + x) * 4) as usize;
    bytes[at..at + 4].try_into().unwrap()
}

fn hud() -> Vec<u8> {
    (0..HUD_H)
        .flat_map(|y| {
            (0..HUD_W).flat_map(move |x| {
                if (HUD_W / 2..HUD_W * 7 / 8).contains(&x)
                    && (HUD_H / 4..HUD_H * 3 / 4).contains(&y)
                {
                    if x == HUD_W / 2 {
                        [48, 16, 0, 64]
                    } else if (HUD_W * 3 / 4..HUD_W * 3 / 4 + 3).contains(&x) {
                        [255, 255, 255, 255]
                    } else {
                        [96, 32, 0, 128]
                    }
                } else {
                    [0, 0, 0, 0]
                }
            })
        })
        .collect()
}

#[test]
fn present_direct_keeps_native_sdr_pixels_with_a_visible_hud() {
    let ctx = VkContext::global().unwrap();
    eprintln!("adapter {}", ctx.device_name);
    let runner = Runner::new(ctx).unwrap();
    let composer = Composer::new(ctx, VK_FORMAT_B8G8R8A8_UNORM, Output::Sdr).unwrap();
    let scene_bytes: Vec<_> = (0..H)
        .flat_map(|_| {
            (0..W).flat_map(|x| {
                if x < W / 2 && x % 2 == 0 {
                    [224, 176, 120, 255]
                } else {
                    [40, 80, 120, 255]
                }
            })
        })
        .collect();
    let scene = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(28, W, H, 1),
        &scene_bytes,
    );
    let hud = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(28, HUD_W, HUD_H, 1),
        &hud(),
    );
    for placement in [None, Some([0.25 + 0.5 / W as f32, 0.125, 0.95, 0.875])] {
        let planes = [
            Plane {
                image: &scene,
                space: Space::Srgb,
                source: None,
                placement: None,
                key: None,
            },
            Plane {
                image: &hud,
                space: Space::Srgb,
                source: None,
                placement,
                key: None,
            },
        ];
        let before = render(ctx, &composer, &planes, Composition::Legacy, 87);
        let after = render(ctx, &composer, &planes, Composition::PreserveNativeSdr, 87);
        let mut mislabeled = planes.each_ref().map(|p| Plane {
            image: p.image,
            space: p.space,
            source: p.source,
            placement: p.placement,
            key: None,
        });
        mislabeled[1].space = Space::Pq;
        assert_eq!(
            render(ctx, &composer, &mislabeled, Composition::Legacy, 87),
            render(
                ctx,
                &composer,
                &mislabeled,
                Composition::PreserveNativeSdr,
                87
            ),
            "even an RGBA8 source of a PQ plane must stay on the grid"
        );
        let mut changed = 0;
        for y in 0..H {
            for x in 0..W / 4 {
                let [r, g, b, a] = pixel(&scene_bytes, x, y);
                assert_eq!(pixel(&after, x, y), [b, g, r, a], "uncovered scene {x},{y}");
                changed += usize::from(pixel(&before, x, y) != [b, g, r, a]);
            }
        }
        assert!(
            changed > 0,
            "the legacy grid must exercise the scene resampling"
        );
        let got = pixel(&after, W * 5 / 8 + 3, H / 2);
        let want = [60u8, 72, 116, 255];
        assert!(
            got.into_iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
            "HUD blend: {got:?}"
        );
        eprintln!(
            "SDR placement {placement:?}: legacy changed {changed} uncovered pixels, direct changed 0; HUD BGRA={got:?}"
        );
    }
}

#[test]
fn present_mixed_sdr_pq_keeps_the_existing_grid_path() {
    let ctx = VkContext::global().unwrap();
    eprintln!("adapter {}", ctx.device_name);
    let runner = Runner::new(ctx).unwrap();
    let hud = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(28, HUD_W, HUD_H, 1),
        &hud(),
    );
    let pq = (0..H * 3 / 4)
        .flat_map(|y| {
            (0..W * 3 / 4).flat_map(move |x| {
                let code = if (x + y) % 2 == 0 { 520u32 } else { 768 };
                let alpha = if x > W / 2 && y < H / 2 { 1 } else { 3 };
                (code | (code << 10) | (code << 20) | (alpha << 30)).to_le_bytes()
            })
        })
        .collect::<Vec<_>>();
    let scene = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(24, W * 3 / 4, H * 3 / 4, 1),
        &pq,
    );
    let planes = [
        Plane {
            image: &hud,
            space: Space::Srgb,
            source: None,
            placement: None,
            key: None,
        },
        Plane {
            image: &scene,
            space: Space::Pq,
            source: None,
            placement: None,
            key: None,
        },
    ];
    for (vk_format, dxgi) in [
        (VK_FORMAT_B8G8R8A8_UNORM, 87),
        (VK_FORMAT_A2B10G10R10_UNORM_PACK32, 24),
    ] {
        let composer = Composer::new(ctx, vk_format, Output::Sdr).unwrap();
        let before = render(ctx, &composer, &planes, Composition::Legacy, dxgi);
        let after = render(
            ctx,
            &composer,
            &planes,
            Composition::PreserveNativeSdr,
            dxgi,
        );
        assert_eq!(before, after, "mixed SDR/PQ stays on the existing path");
        let forced = render(ctx, &composer, &planes, Composition::Direct, dxgi);
        let changes = before
            .as_chunks::<4>().0.iter()
            .zip(forced.as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            changes > 0,
            "the test must distinguish forced direct from the grid"
        );
        eprintln!(
            "mixed SDR/PQ output {dxgi}: forced direct changes {changes} pixels; default changes 0"
        );
    }
}

#[test]
fn a_frame_shown_after_generation_holds_what_the_composer_draws_whole() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let composer = Composer::new(ctx, VK_FORMAT_B8G8R8A8_UNORM, Output::Sdr).unwrap();
    let scene_bytes: Vec<_> = (0..H)
        .flat_map(|y| (0..W).flat_map(move |x| [(x * 2) as u8, (y * 3) as u8, ((x + y) % 251) as u8, 255]))
        .collect();
    let scene = upload(ctx, &runner, NativeImageDesc::tex2d(28, W, H, 1), &scene_bytes);
    let hud = upload(ctx, &runner, NativeImageDesc::tex2d(28, HUD_W, HUD_H, 1), &hud());
    let extent = VkExtent2D { width: W, height: H };
    for placement in [None, Some([0.25 + 0.5 / W as f32, 0.125, 0.95, 0.875])] {
        let planes = [
            Plane { image: &scene, space: Space::Srgb, source: None, placement: None, key: None },
            Plane { image: &hud, space: Space::Srgb, source: None, placement, key: None },
        ];
        let whole = render(ctx, &composer, &planes, Composition::PreserveNativeSdr, 87);
        let over = composer.split(&planes, extent, true).expect("two SDR planes over a whole-screen scene split");
        let (frame, frame_view) = target(ctx, &composer, 87);
        let shown = render_with(ctx, &composer, 87, |cmd, output, view, extent| {
            composer.record_scene(cmd, &planes, frame.image, frame_view, extent, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
            composer.record_shown(
                cmd,
                (frame.image, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL),
                (output, view, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL),
                extent,
                &over,
            );
        });
        unsafe { (ctx.dev.destroy_image_view)(ctx.device, frame_view, std::ptr::null()) };
        assert_eq!(shown, whole, "placement {placement:?}");
        let mut pq = planes;
        pq[1].space = Space::Pq;
        assert!(composer.split(&pq, extent, true).is_none(), "a PQ plane is composed whole, before generation");
        assert!(composer.split(&planes, extent, false).is_none(), "an HDR10 output is composed whole, before generation");
    }
}

/// `W`x`H` of R10G10B10A2 PQ codes, opaque: each texel's code for its column, per channel.
fn pq_columns(ctx: &'static VkContext, runner: &Runner, column: impl Fn(u32) -> [u32; 3]) -> NativeImage {
    let bytes: Vec<u8> = (0..H)
        .flat_map(|_| (0..W).flat_map(|x| {
            let [r, g, b] = column(x);
            (r | g << 10 | b << 20 | 3 << 30).to_le_bytes()
        }))
        .collect();
    upload(ctx, runner, NativeImageDesc::tex2d(24, W, H, 1), &bytes)
}

fn rgb10(bytes: &[u8], x: u32) -> [u32; 3] {
    let packed = u32::from_le_bytes(pixel(bytes, x, H / 2));
    [packed & 0x3ff, (packed >> 10) & 0x3ff, (packed >> 20) & 0x3ff]
}

/// What the splash's probe reads of an HDR title: its PQ codes as the sRGB an SDR plane beside it in HDR10 shows
/// (SDR white at 203 nits, the settings' default), drawn on the card.
#[test]
fn a_pq_plane_on_an_sdr_output_reads_as_the_srgb_it_shows_beside_sdr_planes() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    // PQ 10-bit codes: 594 is 203 nits (SDR white), 520 is 100 nits (linear 0.49 of it).
    let bands = [("SDR white", [594; 3], [255, 255, 255]), ("100 nits", [520; 3], [187, 187, 187]), ("black", [0; 3], [0, 0, 0]), ("BT.2020 red", [594, 0, 0], [255, 0, 0])];
    let image = pq_columns(ctx, &runner, |x| bands[(x * 4 / W) as usize].1);
    let composer = Composer::new(ctx, VK_FORMAT_R8G8B8A8_UNORM, Output::Sdr).unwrap();
    let plane = Plane { image: &image, space: Space::Pq, source: None, placement: None, key: None };
    let got = render_with(ctx, &composer, 28, |cmd, output, view, extent| {
        composer.record_alone(cmd, &[plane], (output, view), extent, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    });
    for (i, (what, _, want)) in bands.into_iter().enumerate() {
        let [r, g, b, _] = pixel(&got, W * i as u32 / 4 + W / 8, H / 2);
        let near = [r, g, b].iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 2);
        assert!(near, "{what}: {:?}, want {want:?}", [r, g, b]);
    }
}

/// The splash over an HDR title: SDR planes alone compose in HDR10 at UI white, and a PQ plane keyed with an sRGB
/// colour is keyed by what it shows as SDR.
#[test]
fn an_hdr10_output_takes_sdr_planes_alone_and_keys_a_pq_plane_by_its_sdr_colour() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let composer = Composer::new(ctx, VK_FORMAT_A2B10G10R10_UNORM_PACK32, Output::Hdr10).unwrap();
    let fill = |rgba: [u8; 4]| upload(ctx, &runner, NativeImageDesc::tex2d(28, W, H, 1), &rgba.repeat((W * H) as usize));
    let compose = |planes: &[Plane]| {
        render_with(ctx, &composer, 24, |cmd, output, view, extent| {
            let composition = composer.prepare_hdr10(planes, extent).expect("an HDR10 composition");
            composer.record_prepared_hdr10(cmd, &composition, output, view, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        })
    };
    let near = |got: [u32; 3], want: u32| got.iter().all(|c| c.abs_diff(want) <= 3);

    let white = fill([255, 255, 255, 255]);
    let sdr = Plane { image: &white, space: Space::Srgb, source: None, placement: None, key: None };
    let got = rgb10(&compose(&[sdr]), W / 2);
    assert!(near(got, 594), "SDR white alone is 203 nits (PQ 594): {got:?}");

    let black = fill([0, 0, 0, 255]);
    let transparent = fill([255, 255, 255, 0]);
    let shown = compose(&[
        Plane { image: &black, ..sdr },
        Plane { image: &transparent, space: Space::Pq, ..sdr },
    ]);
    let got = rgb10(&shown, W / 2);
    assert!(near(got, 0), "a transparent PQ plane left light over black: {got:?}");

    let frame = pq_columns(ctx, &runner, |x| if x < W / 2 { [594; 3] } else { [520; 3] });
    let planes = [
        Plane { image: &black, ..sdr },
        Plane { image: &frame, space: Space::Pq, source: None, placement: None, key: Some([1.0, 1.0, 1.0, 0.03]) },
    ];
    let shown = compose(&planes);
    let (keyed, kept) = (rgb10(&shown, W / 4), rgb10(&shown, W * 3 / 4));
    assert!(near(keyed, 0), "PQ SDR white keyed out by an sRGB white key: {keyed:?}");
    assert!(near(kept, 520), "PQ 100 nits kept: {kept:?}");
}
