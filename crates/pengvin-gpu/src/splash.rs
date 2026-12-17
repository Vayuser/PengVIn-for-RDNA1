use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::OnceLock;
use pengvin_probe::Mutex;
use std::time::{Duration, Instant};

use crate::vk::context::VkContext;
use crate::vk::ffi::*;
use crate::splash_layout as lay;
use crate::vk::compose::Space;
use crate::vk::{NativeImage, Plane, VkError};

/// One way only. A key during the boot does not close it; one once the first screen is up does, even before a frame of it is drawn.
static STATE: AtomicU8 = AtomicU8::new(BOOT);
const BOOT: u8 = 0;
const ARMED: u8 = 1;
const CLOSED: u8 = 2;
const CLOSING: u8 = 3;
const HOLD_MAX: Duration = Duration::from_secs(4);
static CLOSING_AT: Mutex<Option<Instant>> = Mutex::new(None);
static ARMED_AT: Mutex<Option<Instant>> = Mutex::new(None);
static STARTED: OnceLock<Instant> = OnceLock::new();

/// The title's empty first screen's colour (red, green, blue, 0..1) as an SDR plane shows it.
const KEY_RGB: [f32; 3] = [32.0 / 255.0, 32.0 / 255.0, 44.0 / 255.0];
/// How far from the key a texel may be and still be keyed out (it fades in up to twice that).
const KEY_TOLERANCE: f32 = 0.03;
/// The first screen's colour as this run's title draws it, read back as sRGB: KEY_RGB in SDR, but in HDR at the
/// title's own UI white, which the read-back may put brighter or dimmer. Learned once, from the probe.
static SEEN_KEY: OnceLock<[f32; 3]> = OnceLock::new();

fn key() -> [f32; 3] {
    SEEN_KEY.get().copied().unwrap_or(KEY_RGB)
}

static BACKGROUND: OnceLock<[u8; 3]> = OnceLock::new();
static PROMPTS: Mutex<Option<([u32; 2], [i32; 4])>> = Mutex::new(None);
struct Crop {
    rgba: Vec<u8>,
    size: [u32; 2],
    place: [f32; 4],
    frame: [u32; 2],
}
static CROP: Mutex<Option<Crop>> = Mutex::new(None);
/// The images are leaked: a frame in flight may still be reading the last.
static LAST_CROP: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static LEAKED: AtomicU32 = AtomicU32::new(0);
static SHOWN: Mutex<Option<(&'static NativeImage, [f32; 4], [u32; 2])>> = Mutex::new(None);
static ASPECT: OnceLock<f32> = OnceLock::new();
fn kept_place() -> &'static Mutex<Option<[f32; 4]>> {
    static PLACE: Mutex<Option<[f32; 4]>> = Mutex::new(None);
    &PLACE
}
static LOADED_BYTES: AtomicU64 = AtomicU64::new(0);
static LOADED_REQUESTS: AtomicU64 = AtomicU64::new(0);
static PROBING: AtomicBool = AtomicBool::new(false);
static PROBE_TICK: AtomicU32 = AtomicU32::new(0);
const PROBE_BOTTOM: f32 = 0.20;
const PROBE_EVERY: u32 = 6;
const VERSION_RGB: [u8; 3] = [78, 78, 84];
/// The logo's red (`.cls-6` in splash.svg), also the load bar's fill.
const LOGO_RED: [u8; 3] = [0xd0, 0x1b, 0x33];
/// What the logo (transparent in splash.svg) is drawn on, and the screen around it.
const LOGO_BACKGROUND: [u8; 3] = [0x11, 0x11, 0x11];
pub fn loaded(bytes: u64) {
    LOADED_BYTES.fetch_add(bytes, Ordering::Relaxed);
    LOADED_REQUESTS.fetch_add(1, Ordering::Relaxed);
}

pub fn first_screen(up: bool) {
    if up {
        arm();
    } else if STATE.load(Ordering::Relaxed) == ARMED {
        dismiss();
    }
}

pub fn arm() {
    if STATE
        .compare_exchange(BOOT, ARMED, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        *ARMED_AT.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
        if let Some(started) = STARTED.get() {
            let took = started.elapsed();
            remember_load(LOADED_BYTES.load(Ordering::Relaxed));
            tracing::info!(
                boot_ms = took.as_millis() as u64,
                loaded_mb = LOADED_BYTES.load(Ordering::Relaxed) / 1_000_000,
                loaded_requests = LOADED_REQUESTS.load(Ordering::Relaxed),
                "splash: the first screen is up"
            );
        }
    }
}

pub fn dismiss() {
    if STATE
        .compare_exchange(ARMED, CLOSING, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        *CLOSING_AT.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
        if PICTURE.get().is_some_and(Option::is_some) {
            tracing::info!("splash: the first screen was left; the picture stays until the next screen");
        }
    }
}

fn close() {
    if STATE
        .compare_exchange(CLOSING, CLOSED, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
        && PICTURE.get().is_some_and(Option::is_some)
    {
        tracing::info!("splash: no longer drawn");
    }
}

static PICTURE: OnceLock<Option<NativeImage>> = OnceLock::new();
fn load_file() -> std::path::PathBuf {
    crate::settings::settings().cache.join("splash-boot-load.txt")
}

fn expected_load() -> Option<u64> {
    static TOTAL: OnceLock<Option<u64>> = OnceLock::new();
    *TOTAL.get_or_init(|| {
        let bytes = std::fs::read_to_string(load_file()).ok()?.trim().parse::<u64>().ok()?;
        (bytes >= 10_000_000).then_some(bytes)
    })
}

fn remember_load(bytes: u64) {
    let _ = std::fs::write(load_file(), bytes.to_string());
}

pub(crate) fn load_progress(loaded: u64, total: u64) -> f32 {
    (loaded as f64 / total.max(1) as f64).clamp(0.0, 0.99) as f32
}

fn bar_images(ctx: &'static VkContext) -> Option<(&'static NativeImage, &'static NativeImage)> {
    static BAR: OnceLock<Option<(NativeImage, NativeImage)>> = OnceLock::new();
    BAR.get_or_init(|| {
        upload(ctx, 1, 1, &[46, 46, 46, 46])
            .and_then(|t| upload(ctx, 1, 1, &[LOGO_RED[0], LOGO_RED[1], LOGO_RED[2], 255]).map(|f| (t, f)))
            .inspect_err(|e| tracing::warn!(error = %e, "splash: no load bar"))
            .ok()
    })
    .as_ref()
    .map(|(t, f)| (t, f))
}

/// The splash's planes in place of the title's, over `ui`: the title's last plane, its UI, in whatever space it has.
pub(crate) fn planes<'a>(
    ctx: &'static VkContext,
    ui: Option<Plane<'a>>,
) -> Vec<Plane<'a>> {
    if STATE.load(Ordering::Relaxed) == CLOSING
        && CLOSING_AT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some_and(|at| at.elapsed() > HOLD_MAX)
    {
        close();
    }
    if STATE.load(Ordering::Relaxed) == CLOSED || !crate::settings::settings().splash {
        return Vec::new();
    }
    let started = *STARTED.get_or_init(Instant::now);
    if STATE.load(Ordering::Relaxed) == BOOT {
        static LOGGED: AtomicU64 = AtomicU64::new(0);
        let second = started.elapsed().as_secs();
        if LOGGED.swap(second + 1, Ordering::Relaxed) <= second {
            tracing::info!(
                second,
                loaded_mb = LOADED_BYTES.load(Ordering::Relaxed) / 1_000_000,
                loaded_requests = LOADED_REQUESTS.load(Ordering::Relaxed),
                "splash: loaded so far"
            );
        }
    }
    let Some(picture) = picture(ctx) else {
        return Vec::new();
    };
    if STATE.load(Ordering::Relaxed) == CLOSED {
        return Vec::new();
    }
    let whole = |image| Plane {
        image,
        space: Space::Srgb,
        source: None,
        placement: None,
        key: None,
    };
    let frame = ui.map(|p| p.image);
    let [tw, th] = frame.map_or([1920, 1080], |f| [f.desc.width, f.desc.height]);
    let (fw, fh) = canvas([tw, th]);
    let lo = lay::layout(fw, fh, picture.desc.width as f32 / picture.desc.height as f32);
    let mut out = Vec::new();
    let wide = window_size().map_or(fw as u32, |(w, _)| w.max(1));
    let filled = background(ctx, [wide, ((wide as f32 * fh / fw).round() as u32).max(1)]);
    if let Some(fill) = filled {
        out.push(whole(fill));
    }
    out.push(Plane {
        placement: filled.map(|_| lo.logo),
        ..whole(picture)
    });
    let armed = *ARMED_AT.lock().unwrap_or_else(|p| p.into_inner());
    if STATE.load(Ordering::Relaxed) == BOOT
        && SHOWN.lock().unwrap_or_else(|p| p.into_inner()).is_none()
        && let Some((track, fill)) = bar_images(ctx)
    {
        let [l, t, r, b] = lo.bar;
        let (from, to) = match expected_load() {
            Some(total) => (0.0, load_progress(LOADED_BYTES.load(Ordering::Relaxed), total)),
            None => {
                let phase = started.elapsed().as_secs_f32() % 2.0;
                let start = (1.0 - (phase - 1.0).abs()) * 0.75;
                (start, start + 0.25)
            }
        };
        out.push(Plane {
            placement: Some(lo.bar),
            ..whole(track)
        });
        out.push(Plane {
            placement: Some([l + (r - l) * from, t, l + (r - l) * to, b]),
            ..whole(fill)
        });
    }
    if let Some(text) = version_image(ctx) {
        let (w, h) = (text.desc.width as f32, text.desc.height as f32);
        let tall = lo.version_height * fh * h / crate::splash_font::CAP as f32;
        let wide = (tall * w / h).min(0.9 * fw);
        let (half_w, half_h) = (wide * 0.5 / fw, (wide * h / w) * 0.5 / fh);
        out.push(Plane {
            placement: Some([
                lo.version[0] - half_w,
                lo.version[1] - half_h,
                lo.version[0] + half_w,
                lo.version[1] + half_h,
            ]),
            ..whole(text)
        });
    }
    if STATE.load(Ordering::Relaxed) != CLOSING
        && let Some(ui) = ui
    {
        if let Some(c) = CROP.lock().unwrap_or_else(|p| p.into_inner()).take() {
            match upload(ctx, c.size[0], c.size[1], &c.rgba) {
                // shortcut: the images are leaked, so after 64 the last stays; upgrade to a retired list freed after a few frames.
                Ok(image) if LEAKED.fetch_add(1, Ordering::Relaxed) < 64 => {
                    let image: &'static NativeImage = Box::leak(Box::new(image));
                    *SHOWN.lock().unwrap_or_else(|p| p.into_inner()) =
                        Some((image, c.place, c.frame));
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "splash: the prompts were not uploaded"),
            }
        }
        let shown = *SHOWN.lock().unwrap_or_else(|p| p.into_inner());
        match shown {
            Some((image, place, size)) if size == [tw, th] => out.push(Plane {
                placement: Some(place),
                ..whole(image)
            }),
            // Keyed where the title will show it on this canvas, which may be wider than it. A PQ frame only once
            // its own first screen is seen: the title picks its UI white in HDR, so KEY_RGB may miss and veil the
            // picture.
            None if (ui.space == Space::Srgb || SEEN_KEY.get().is_some())
                && armed.is_some_and(|at| at.elapsed() > Duration::from_secs(1)) =>
            {
                let inset = (1.0 - (tw as f32 / th as f32) / (fw / fh)).max(0.0) / 2.0;
                let [r, g, b] = key();
                out.push(Plane {
                    key: Some([r, g, b, KEY_TOLERANCE]),
                    placement: Some([inset, 0.0, 1.0 - inset, 1.0]),
                    space: ui.space,
                    ..whole(ui.image)
                })
            }
            _ => {}
        }
    }
    out
}

/// Reads the title's UI plane back (as sRGB, whatever its space) for the prompts and the next screen.
pub(crate) fn probe(ui: Plane<'_>, waits: &[(VkSemaphore, u64)]) {
    let frame = ui.image;
    let state = STATE.load(Ordering::Relaxed);
    if !matches!(state, BOOT | ARMED | CLOSING) || !crate::settings::settings().splash {
        return;
    }
    if !PROBE_TICK.fetch_add(1, Ordering::Relaxed).is_multiple_of(PROBE_EVERY)
        || PROBING.swap(true, Ordering::Relaxed)
    {
        return;
    }
    let (w, h) = (frame.desc.width, frame.desc.height);
    if state == CLOSING {
        let rect = [0, 0, w as i32, (h as f32 * 0.2) as i32];
        let done = Box::new(move |_: u32, _: u32, rgba: &[u8]| {
            if !lay::is_flat(rgba, key()) {
                close();
            }
            PROBING.store(false, Ordering::Relaxed);
        });
        if !crate::d3d12x::capture::read_region(ui, rect, waits, done) {
            PROBING.store(false, Ordering::Relaxed);
        }
        return;
    }
    let top = ((h as f32 * (1.0 - PROBE_BOTTOM)) as u32).min(h.saturating_sub(1));
    let rect = [0, top as i32, w as i32, (h - top) as i32];
    let Some(&aspect) = ASPECT.get() else {
        PROBING.store(false, Ordering::Relaxed);
        return;
    };
    let scale = if ui.space == Space::Pq {
        let hdr = crate::vk::hdr_settings();
        hdr.paper_white / hdr.ui_white
    } else {
        1.0
    };
    let done = Box::new(move |sw: u32, sh: u32, rgba: &[u8]| {
        if SEEN_KEY.get().is_none()
            && let Some(seen) = lay::scaled_key(lay::corner_colour(rgba, sw, sh), KEY_RGB, scale)
        {
            let _ = SEEN_KEY.set(seen);
            tracing::info!(?seen, "splash: the title's first screen seen, its colour is the key");
        }
        let key = key();
        let mut found = lay::prompts_box(rgba, sw, sh, top, key);
        let mut kept = PROMPTS.lock().unwrap_or_else(|p| p.into_inner());
        if let (Some(b), Some((size, old))) = (found, *kept)
            && size == [w, h]
            && (0..4).all(|i| (b[i] - old[i]).abs() <= 3)
        {
            found = Some(old);
        }
        let now = found.map(|b| ([w, h], b));
        if *kept != now {
            tracing::info!(?found, width = w, height = h, "splash: the prompts moved");
        }
        *kept = now;
        drop(kept);
        let Some(b) = found else {
            *SHOWN.lock().unwrap_or_else(|p| p.into_inner()) = None;
            *LAST_CROP.lock().unwrap_or_else(|p| p.into_inner()) = None;
            PROBING.store(false, Ordering::Relaxed);
            return;
        };
        let (fw, fh) = canvas([w, h]);
        let lo = lay::layout(fw, fh, aspect);
        let (_, spot) = lay::prompts_spot(fw, fh, b, lo.row, lo.scale);
        let size = [
            ((spot[2] - spot[0]) * fw).round().max(1.0) as u32,
            ((spot[3] - spot[1]) * fh).round().max(1.0) as u32,
        ];
        // On whole texels, so they are drawn 1:1 and not blurred by the placement.
        let left = (lo.row[0] * fw - size[0] as f32 * 0.5).round();
        let top_px = (lo.row[1] * fh - size[1] as f32 * 0.5).round();
        let place = [left / fw, top_px / fh, (left + size[0] as f32) / fw, (top_px + size[1] as f32) / fh];
        let strip_box = [b[0], b[1] - top as i32, b[2], b[3]];
        let image = lay::prompts_image(rgba, sw, strip_box, key, size[0], size[1]);
        let mut last = LAST_CROP.lock().unwrap_or_else(|p| p.into_inner());
        if last.as_ref() != Some(&image) || *kept_place().lock().unwrap_or_else(|p| p.into_inner()) != Some(place) {
            *last = Some(image.clone());
            *kept_place().lock().unwrap_or_else(|p| p.into_inner()) = Some(place);
            *CROP.lock().unwrap_or_else(|p| p.into_inner()) =
                Some(Crop { rgba: image, size, place, frame: [w, h] });
        }
        PROBING.store(false, Ordering::Relaxed);
    });
    if !crate::d3d12x::capture::read_region(ui, rect, waits, done) {
        PROBING.store(false, Ordering::Relaxed);
    }
}

/// The window in pixels. X11 gives none here: the wide output the loader listed.
fn window_size() -> Option<(u32, u32)> {
    pengvin_win32::window::client_size().or_else(pengvin_loader::resolution::listed_wide)
}

fn canvas([w, h]: [u32; 2]) -> (f32, f32) {
    lay::canvas_size([w as f32, h as f32], window_size())
}

fn background(ctx: &'static VkContext, size: [u32; 2]) -> Option<&'static NativeImage> {
    static FILLS: Mutex<Vec<([u32; 2], &'static NativeImage)>> = Mutex::new(Vec::new());
    let [r, g, b] = *BACKGROUND.get()?;
    let mut fills = FILLS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(&(_, image)) = fills.iter().find(|(s, _)| *s == size) {
        return Some(image);
    }
    // shortcut: a window resized through more than 8 sizes during the boot keeps the last fill.
    if fills.len() >= 8 {
        return fills.last().map(|&(_, image)| image);
    }
    let rgba = [r, g, b, 255].repeat(size[0] as usize * size[1] as usize);
    let image = upload(ctx, size[0], size[1], &rgba)
        .inspect_err(|e| tracing::warn!(error = %e, "splash: no background"))
        .ok()?;
    let image: &'static NativeImage = Box::leak(Box::new(image));
    fills.push((size, image));
    Some(image)
}

static COMMIT: OnceLock<String> = OnceLock::new();

/// The commit shown under the picture.
pub fn set_commit(commit: String) {
    let _ = COMMIT.set(commit);
}

fn version_image(ctx: &'static VkContext) -> Option<&'static NativeImage> {
    static LINE: OnceLock<Option<NativeImage>> = OnceLock::new();
    LINE.get_or_init(|| {
        let text = lay::version_text(env!("CARGO_PKG_VERSION"), COMMIT.get().map(String::as_str))?;
        let (w, h, rgba) = lay::text_pixels(&text, VERSION_RGB)?;
        tracing::info!(%text, "splash: version line");
        upload(ctx, w, h, &rgba)
            .inspect_err(|e| tracing::warn!(error = %e, "splash: no version line"))
            .ok()
    })
    .as_ref()
}

fn picture(ctx: &'static VkContext) -> Option<&'static NativeImage> {
    PICTURE
        .get_or_init(|| {
            if !crate::settings::settings().splash {
                return None;
            }
            // As tall as the layout draws it on this window, so it is never scaled up.
            let height = window_size().map_or(1080, |(_, h)| h);
            let height = (lay::LOGO_HEIGHT * height as f32).round().max(1.0) as u32;
            let loaded = rasterise(include_bytes!("../../../assets/splash.svg"), height)
                .and_then(|(w, h, rgba)| {
                    let _ = BACKGROUND.set(lay::corner_colour(&rgba, w, h));
                    let _ = ASPECT.set(w as f32 / h as f32);
                    upload(ctx, w, h, &rgba).map_err(|e| e.to_string())
                });
            match loaded {
                Ok(image) => {
                    tracing::info!(width = image.desc.width, height = image.desc.height, "splash: drawn from the first frame, rasterised from splash.svg");
                    Some(image)
                }
                Err(why) => {
                    tracing::warn!(%why, "splash: not drawn");
                    None
                }
            }
        })
        .as_ref()
}

/// The logo (an SVG) rasterised `height` pixels tall, as RGBA.
pub(crate) fn rasterise(svg: &[u8], height: u32) -> Result<(u32, u32, Vec<u8>), String> {
    let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default()).map_err(|e| e.to_string())?;
    let scale = height as f32 / tree.size().height();
    let width = (tree.size().width() * scale).round() as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height).ok_or("empty picture")?;
    let [r, g, b] = LOGO_BACKGROUND;
    pixmap.fill(resvg::tiny_skia::Color::from_rgba8(r, g, b, 255));
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    // Premultiplied alpha, but the background fill makes every pixel opaque.
    Ok((width, height, pixmap.take()))
}

fn upload(
    ctx: &'static VkContext,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<NativeImage, VkError> {
    const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
    let image = NativeImage::create(
        ctx,
        crate::vk::NativeImageDesc::tex2d(DXGI_FORMAT_R8G8B8A8_UNORM, width, height, 1),
    )?;
    let staging = ctx.create_buffer(
        rgba.len() as u64,
        VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
        false,
    )?;
    if staging.mapped.is_null() {
        ctx.destroy_buffer_alloc(staging);
        return Err(VkError::InvalidArgument(
            "splash: staging buffer not mapped".into(),
        ));
    }
    // SAFETY: our mapped staging buffer, `rgba.len()` bytes.
    unsafe { std::ptr::copy_nonoverlapping(rgba.as_ptr(), staging.mapped, rgba.len()) };
    let queue = ctx.graphics_queue();
    let mut pool = VK_NULL_HANDLE;
    let mut fence = VK_NULL_HANDLE;
    // Set once the copy is submitted: the objects below may be in use until its fence is signalled.
    let mut submitted = false;
    let result = (|| {
        let pool_info = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_TRANSIENT_BIT,
            queueFamilyIndex: queue.family(),
        };
        VkError::check("vkCreateCommandPool(splash)", unsafe {
            (ctx.dev.create_command_pool)(ctx.device, &pool_info, std::ptr::null(), &mut pool)
        })?;
        let fence_info = VkFenceCreateInfo {
            sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
        };
        VkError::check("vkCreateFence(splash)", unsafe {
            (ctx.dev.create_fence)(ctx.device, &fence_info, std::ptr::null(), &mut fence)
        })?;
        let alloc_info = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: 1,
        };
        let mut cmd: VkCommandBuffer = 0;
        VkError::check("vkAllocateCommandBuffers(splash)", unsafe {
            (ctx.dev.allocate_command_buffers)(ctx.device, &alloc_info, &mut cmd)
        })?;
        let begin = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            pInheritanceInfo: std::ptr::null(),
        };
        VkError::check("vkBeginCommandBuffer(splash)", unsafe {
            (ctx.dev.begin_command_buffer)(cmd, &begin)
        })?;
        let range = VkImageSubresourceRange {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            baseMipLevel: 0,
            levelCount: 1,
            baseArrayLayer: 0,
            layerCount: 1,
        };
        let barrier = |old, new, src: (VkFlags64, VkFlags64), dst: (VkFlags64, VkFlags64)| {
            let b = VkImageMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
                pNext: std::ptr::null(),
                srcStageMask: src.0,
                srcAccessMask: src.1,
                dstStageMask: dst.0,
                dstAccessMask: dst.1,
                oldLayout: old,
                newLayout: new,
                srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                image: image.image,
                subresourceRange: range,
            };
            let dep = VkDependencyInfo {
                sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                pNext: std::ptr::null(),
                dependencyFlags: 0,
                memoryBarrierCount: 0,
                pMemoryBarriers: std::ptr::null(),
                bufferMemoryBarrierCount: 0,
                pBufferMemoryBarriers: std::ptr::null(),
                imageMemoryBarrierCount: 1,
                pImageMemoryBarriers: &b,
            };
            // SAFETY: a command buffer being recorded; the barrier lives for the call.
            unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
        };
        barrier(
            VK_IMAGE_LAYOUT_UNDEFINED,
            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
            (VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT, 0),
            (VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT),
        );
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
            imageOffset: VkOffset3D::default(),
            imageExtent: VkExtent3D {
                width,
                height,
                depth: 1,
            },
        };
        let copy = VkCopyBufferToImageInfo2 {
            sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
            pNext: std::ptr::null(),
            srcBuffer: staging.buffer,
            dstImage: image.image,
            dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
            regionCount: 1,
            pRegions: &region,
        };
        // SAFETY: as above.
        unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &copy) };
        barrier(
            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
            VK_IMAGE_LAYOUT_GENERAL,
            (VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT),
            (
                VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
                VK_ACCESS_2_SHADER_READ_BIT,
            ),
        );
        VkError::check("vkEndCommandBuffer(splash)", unsafe {
            (ctx.dev.end_command_buffer)(cmd)
        })?;
        let cmd_info = VkCommandBufferSubmitInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            pNext: std::ptr::null(),
            commandBuffer: cmd,
            deviceMask: 0,
        };
        let submit = VkSubmitInfo2 {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            pNext: std::ptr::null(),
            flags: 0,
            waitSemaphoreInfoCount: 0,
            pWaitSemaphoreInfos: std::ptr::null(),
            commandBufferInfoCount: 1,
            pCommandBufferInfos: &cmd_info,
            signalSemaphoreInfoCount: 0,
            pSignalSemaphoreInfos: std::ptr::null(),
        };
        queue.submit2(ctx, &[submit], fence)?;
        submitted = true;
        ctx.wait_fence(fence)
    })();
    // Submitted but the wait ended without the completion known: the fence, pool, staging buffer and image may still be in use, so they are kept (a lost device frees them).
    let lost = matches!(result, Err(VkError::Vulkan(_, VK_ERROR_DEVICE_LOST)));
    if submitted && result.is_err() && !lost {
        tracing::warn!(error = ?result, "splash: the upload's end is not known; its objects are kept");
        // (The staging buffer is plain handles: returning here, before it is destroyed, keeps it.)
        let _kept = std::mem::ManuallyDrop::new(image);
        return Err(VkError::InvalidArgument(
            "splash: upload not known to have ended".into(),
        ));
    }
    // SAFETY: our own objects; the submission finished (or never started).
    unsafe {
        if fence != VK_NULL_HANDLE {
            (ctx.dev.destroy_fence)(ctx.device, fence, std::ptr::null());
        }
        if pool != VK_NULL_HANDLE {
            (ctx.dev.destroy_command_pool)(ctx.device, pool, std::ptr::null());
        }
    }
    ctx.destroy_buffer_alloc(staging);
    result.map(|()| image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logo_rasterises_at_the_asked_height_opaque_on_its_own_background_with_the_load_bars_red() {
        const LOGO: &[u8] = include_bytes!("../../../assets/splash.svg");
        // (height, width): the viewBox is 1795 x 1506.
        let cases = [(803, 957), (1071, 1277), (1606, 1914), (360, 429)];
        for (height, want_width) in cases {
            let (w, h, rgba) = rasterise(LOGO, height).unwrap();
            assert_eq!((w, h), (want_width, height), "size at {height}");
            assert_eq!(rgba.len(), (w * h * 4) as usize, "bytes at {height}");
            assert!(rgba.chunks(4).all(|p| p[3] == 255), "opaque at {height}");
            assert_eq!(lay::corner_colour(&rgba, w, h), LOGO_BACKGROUND, "background at {height}");
            assert!(rgba.chunks(4).any(|p| p[..3] == LOGO_RED), "red at {height}");
        }
    }
}
