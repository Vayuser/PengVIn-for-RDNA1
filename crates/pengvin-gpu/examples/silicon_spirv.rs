use std::os::unix::fs::MetadataExt;

use pengvin_gpu::vk::VkContext;
use pengvin_gpu::vk::ffi::{
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT, VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, VkExtensionProperties,
    VkPhysicalDeviceDrmPropertiesEXT, VkPhysicalDeviceProperties2,
};
use pengvin_gpu::vk::harness::Runner;
use pengvin_shader::harness::silicon::program::Whole;
use pengvin_shader::{HostGfx, Target, translate_gfx10_to_spirv};

const SPACE: (u64, u64) = (4 << 20, 1 << 37);

fn fail(code: i32, text: &str) -> ! {
    eprintln!("silicon_spirv: {text}");
    std::process::exit(code);
}

fn node_numbers(node: &str) -> Result<(i64, i64), String> {
    let rdev = std::fs::metadata(node).map_err(|e| format!("{node}: {e}"))?.rdev();
    let major = (rdev >> 8 & 0xfff) | (rdev >> 32 & !0xfff);
    let minor = (rdev & 0xff) | (rdev >> 12 & !0xff);
    Ok((major as i64, minor as i64))
}

/// `MESA_VK_DEVICE_SELECT=vendor:device!` exposes only that device; two cards of one model share the ids.
fn select_hint(node: &str) -> String {
    let name = std::path::Path::new(node).file_name().and_then(|n| n.to_str()).unwrap_or("");
    let id = |what: &str| {
        std::fs::read_to_string(format!("/sys/class/drm/{name}/device/{what}"))
            .ok()
            .map(|v| v.trim().trim_start_matches("0x").to_owned())
    };
    match (id("vendor"), id("device")) {
        (Some(v), Some(d)) => format!("; run with MESA_VK_DEVICE_SELECT={v}:{d}! to give Vulkan only that card"),
        _ => String::new(),
    }
}

fn device_render_node(ctx: &VkContext) -> Option<(i64, i64)> {
    let mut count = 0u32;
    unsafe { (ctx.inst.enumerate_device_extension_properties)(ctx.physical_device, std::ptr::null(), &mut count, std::ptr::null_mut()) };
    let mut exts: Vec<VkExtensionProperties> = (0..count).map(|_| unsafe { std::mem::zeroed() }).collect();
    unsafe { (ctx.inst.enumerate_device_extension_properties)(ctx.physical_device, std::ptr::null(), &mut count, exts.as_mut_ptr()) };
    let offered = exts.iter().take(count as usize).any(|e| {
        let name = unsafe { std::ffi::CStr::from_ptr(e.extensionName.as_ptr()) };
        name == c"VK_EXT_physical_device_drm"
    });
    if !offered {
        return None;
    }
    let mut drm: VkPhysicalDeviceDrmPropertiesEXT = unsafe { std::mem::zeroed() };
    drm.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT;
    let mut props2 = VkPhysicalDeviceProperties2 {
        sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
        pNext: (&raw mut drm).cast(),
        properties: unsafe { std::mem::zeroed() },
    };
    unsafe { (ctx.inst.get_physical_device_properties2)(ctx.physical_device, &mut props2) };
    (drm.hasRender != 0).then_some((drm.renderMajor, drm.renderMinor))
}

/// RADV's `radv_should_use_wgp_mode` (Mesa 26.3.1): CU with LDS, WGP without; a `Workgroup` variable NIR drops reads CU here, WGP there.
fn radv_mode(words: &[u32]) -> &'static str {
    const OP_VARIABLE: u32 = 59;
    const WORKGROUP: u32 = 4;
    let mut at = 5;
    while at < words.len() {
        let (count, op) = ((words[at] >> 16) as usize, words[at] & 0xffff);
        if count == 0 {
            break;
        }
        if op == OP_VARIABLE && words.get(at + 3) == Some(&WORKGROUP) {
            return "cu";
        }
        at += count;
    }
    "wgp"
}

fn load(w: &Whole) {
    for (at, bytes) in &w.memory {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), *at as *mut u8, bytes.len()) };
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [fixture, warmup, iters, out, node] = &args[..] else {
        fail(2, "usage: silicon_spirv FIXTURE WARMUP ITERS OUT NODE");
    };
    let count = |v: &str| v.parse::<u32>().unwrap_or_else(|_| fail(2, &format!("{v}: not a count")));
    let (warmup, iters) = (count(warmup), count(iters));
    if iters == 0 {
        fail(2, "at least one timed dispatch");
    }
    let text = std::fs::read_to_string(fixture).unwrap_or_else(|e| fail(2, &format!("{fixture}: {e}")));
    let w = Whole::parse(&text).unwrap_or_else(|e| fail(2, &format!("{fixture}: {e}")));
    if let Some(why) = w.refusals().first() {
        fail(2, &format!("{fixture}: {why}"));
    }
    if let Some((at, bytes)) = w.memory.iter().find(|(at, b)| *at < SPACE.0 || at + b.len() as u64 > SPACE.1) {
        fail(2, &format!("memory at {at:#x} ({} bytes) lies outside the harness's space {:#x}..{:#x}", bytes.len(), SPACE.0, SPACE.1));
    }

    let ctx = VkContext::global().unwrap_or_else(|e| fail(2, &format!("no Vulkan device: {e}")));
    let wanted = node_numbers(node).unwrap_or_else(|e| fail(2, &format!("the console words' render node: {e}")));
    match device_render_node(ctx) {
        Some(got) if got == wanted => {}
        Some((major, minor)) => fail(
            2,
            &format!("the Vulkan device ({}) is render node {major}:{minor}, the console words ran on {node} ({}:{}): a ratio across two cards is not a number{}", ctx.device_name, wanted.0, wanted.1, select_hint(node)),
        ),
        None => fail(2, &format!("the Vulkan device ({}) names no render node (VK_EXT_physical_device_drm): it cannot be held to {node}", ctx.device_name)),
    }
    let host = match ctx.host().generation() {
        Some(HostGfx::Gfx10_3) => HostGfx::Gfx10_3,
        other => fail(2, &format!("the Vulkan device ({}) is {other:?}, not gfx10.3: the console words run only on gfx10.3", ctx.device_name)),
    };
    let runner = Runner::new(ctx).unwrap_or_else(|e| fail(2, &format!("the harness: {e}")));
    runner
        .declare(SPACE)
        .unwrap_or_else(|e| fail(2, &format!("the driver does not map memory at chosen addresses (VK_DRIVER_FILES of the patched Mesa): {e}")));
    runner.place(&w.memory).unwrap_or_else(|e| fail(2, &format!("the fixture's memory at its addresses: {e}")));
    let target = Target {
        gfx: host,
        native_mix_f16: ctx.host().native_mix_f16,
        compute_derivative_groups: ctx.extensions.compute_derivative_groups,
        ..Target::default()
    };
    let compiled = translate_gfx10_to_spirv(&w.code_bytes(), &w.options(target)).unwrap_or_else(|e| fail(2, &format!("the translation: {e}")));
    let pipeline = runner.pipeline(&compiled.words, w.wave64).unwrap_or_else(|e| fail(2, &format!("the pipeline: {e}")));
    let push = w.push();

    load(&w);
    runner.dispatch_title(pipeline, &push, w.groups).unwrap_or_else(|e| fail(3, &format!("the dispatch: {e}")));
    let mut after = Vec::with_capacity(w.memory_bytes());
    for (at, bytes) in &w.memory {
        after.extend_from_slice(unsafe { std::slice::from_raw_parts(*at as *const u8, bytes.len()) });
    }
    std::fs::write(out, &after).unwrap_or_else(|e| fail(2, &format!("{out}: {e}")));

    load(&w);
    let ns = runner.time_title(pipeline, &push, w.groups, warmup, iters).unwrap_or_else(|e| fail(3, &format!("the timed dispatches: {e}")));
    runner.destroy(pipeline);
    if ns.len() != iters as usize || ns.iter().any(|&t| t.is_nan() || t <= 0.0) {
        fail(5, &format!("{} of {iters} timed dispatches have no time: no time is reported", ns.iter().filter(|&&t| t.is_nan() || t <= 0.0).count()));
    }
    println!("device={}", ctx.device_name);
    println!("gfx={host:?}");
    println!("node={node}");
    // From RADV's rule over these words, not read back from the pipeline.
    println!("mode={}", radv_mode(&compiled.words));
    println!("spirv_words={}", compiled.words.len());
    println!("dispatches={warmup}+{iters}");
    println!("ns={}", ns.iter().map(|t| format!("{t:.0}")).collect::<Vec<_>>().join(" "));
}
