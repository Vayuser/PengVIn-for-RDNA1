use super::*;
use crate::vk::VkContext;

static WANTED: AtomicBool = AtomicBool::new(false);

static OPTIONAL: AtomicBool = AtomicBool::new(false);

pub fn offer() {
    OPTIONAL.store(true, Ordering::Release);
}

pub(crate) fn offered() -> bool {
    requested() || OPTIONAL.load(Ordering::Acquire)
}

pub fn request() {
    WANTED.store(true, Ordering::Release);
}

pub(crate) fn requested() -> bool {
    WANTED.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct View {
    pub view: VkImageView,
    pub image: VkImage,
    pub range: VkImageSubresourceRange,
    pub format: VkFormat,
    pub width: u32,
    pub height: u32,
}

impl View {
    fn of(img: &NativeImage, usage: u32) -> Result<Self, String> {
        let d = &img.desc;
        if d.mip_levels != 1
            || d.array_layers != 1
            || d.samples != 1
            || img.default_view == 0
            || img.effective_usage & usage == 0
        {
            return Err(format!("incompatible XeSS image: {d:?}"));
        }
        Ok(Self {
            view: img.default_view,
            image: img.image,
            range: VkImageSubresourceRange {
                aspectMask: if img.depth_view.is_some() {
                    VK_IMAGE_ASPECT_DEPTH_BIT
                } else {
                    VK_IMAGE_ASPECT_COLOR_BIT
                },
                levelCount: 1,
                layerCount: 1,
                ..Default::default()
            },
            format: img.format_info.vk_format,
            width: d.width,
            height: d.height,
        })
    }
}

fn transition(
    ctx: &VkContext,
    cmd: VkCommandBuffer,
    inputs: &[View; 3],
    from: VkImageLayout,
    to: VkImageLayout,
) {
    let barriers = inputs.map(|input| {
        let mut range = input.range;
        if input.format == VK_D32_SFLOAT_S8_UINT as i32 {
            range.aspectMask |= VK_IMAGE_ASPECT_STENCIL_BIT;
        }
        VkImageMemoryBarrier2 {
            sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
            pNext: std::ptr::null(),
            srcStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            srcAccessMask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
            dstStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            dstAccessMask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
            oldLayout: from,
            newLayout: to,
            srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
            dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
            image: input.image,
            subresourceRange: range,
        }
    });
    let dep = VkDependencyInfo {
        sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        imageMemoryBarrierCount: barriers.len() as u32,
        pImageMemoryBarriers: barriers.as_ptr(),
        ..unsafe { std::mem::zeroed() }
    };
    unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
}

pub fn record(
    list: *const c_void,
    [color, motion, depth, output]: [*const c_void; 4],
    run: impl FnOnce(VkCommandBuffer, [View; 3], View) -> Result<(), String>,
    prepare: impl FnOnce(VkCommandBuffer, &Image, &Image),
) -> Result<(), String> {
    let ctx = backend::get().ok_or("no Vulkan backend")?.ctx;
    let get = |resource| {
        let (addr, desc, _) = texture(resource)?;
        textures::lookup_kept(addr, &desc).ok_or_else(|| String::from("XeSS: image is gone"))
    };
    let (c, color) = get(color)?;
    let (m, motion) = get(motion)?;
    let (z, depth) = get(depth)?;
    if c.format != VK_R16G16B16A16_SFLOAT
        || m.format != VK_R16G16_SFLOAT
        || !matches!(
            z.format,
            VK_D32_SFLOAT_S8_UINT | VK_D32_SFLOAT | VK_R32_SFLOAT
        )
    {
        return Err(format!(
            "unsupported XeSS formats: {}, {}, {}",
            c.format, m.format, z.format
        ));
    }
    let inputs = [
        View::of(&color, VK_IMAGE_USAGE_SAMPLED_BIT)?,
        View::of(&motion, VK_IMAGE_USAGE_SAMPLED_BIT)?,
        View::of(&depth, VK_IMAGE_USAGE_SAMPLED_BIT)?,
    ];
    let (address, desc, dest) = texture(output)?;
    let destination = textures::lookup_native(address, &desc)
        .filter(|img| img.image == dest.image)
        .ok_or("XeSS: output is gone")?;
    let out = if dest.format == VK_R16G16B16A16_SFLOAT {
        destination.clone()
    } else {
        own_image(
            dest.width,
            dest.height,
            DXGI_R16G16B16A16_FLOAT,
            "XeSS output",
        )
        .ok_or("cannot allocate XeSS output")?
    };
    let target = View::of(&out, VK_IMAGE_USAGE_STORAGE_BIT)?;
    list::record_foreign(list.cast::<crate::object::Object>() as This, |cmd| {
        sync::hold(cmd, (color, motion, depth, destination));
        transition(
            ctx,
            cmd,
            &inputs,
            VK_IMAGE_LAYOUT_GENERAL,
            VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        );
        let result = run(cmd, inputs, target);
        transition(
            ctx,
            cmd,
            &inputs,
            VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
            VK_IMAGE_LAYOUT_GENERAL,
        );
        result?;
        if out.image != dest.image {
            blit(cmd, &handle(&out), &dest);
        }
        let usage = match z.format {
            VK_D32_SFLOAT_S8_UINT => FFX_USAGE_DEPTHTARGET | FFX_USAGE_STENCILTARGET,
            VK_D32_SFLOAT => FFX_USAGE_DEPTHTARGET,
            _ => 0,
        };
        prepare(
            cmd,
            &image(&z, FFX_R32_FLOAT, usage),
            &image(&m, FFX_R16G16_FLOAT, 0),
        );
        textures::clear_dirty(address, dest.image);
        upscaler_dispatched(true);
        Ok(())
    })
    .ok_or("XeSS: no recording command buffer")?
}
