use std::time::Instant;
use pengvin_gpu::vk::VkContext;
use pengvin_gpu::vk::ffi::*;

#[repr(C)]
struct VkBufferCopy {
    src_offset: u64,
    dst_offset: u64,
    size: u64,
}

type PfnCmdCopyBuffer =
    unsafe extern "system" fn(VkCommandBuffer, VkBuffer, VkBuffer, u32, *const VkBufferCopy);

const USAGE: &str = "clock_check [MIB] [--queue=graphics|compute|transfer]
  Tests the RADV timestamp tag on the selected queue (default graphics).
  Set radv_enable_transfer_queue=true to expose a dedicated SDMA queue where supported.
  An explicit compute or transfer choice refuses a fallback queue.
  On graphics, radv_buffer_meta_path=-1 forces the buffer copy onto CP DMA.";

fn main() {
    let mut mib = None;
    let mut queue = "graphics".to_owned();
    for arg in std::env::args().skip(1) {
        if arg == "--help" || arg == "-h" {
            println!("{USAGE}");
            return;
        }
        if let Some(value) = arg.strip_prefix("--queue=") {
            queue = value.to_owned();
        } else if mib.is_none()
            && let Ok(count) = arg.parse::<u64>()
        {
            mib = Some(count);
        } else {
            eprintln!("invalid argument {arg}\n{USAGE}");
            std::process::exit(2);
        }
    }
    if !matches!(queue.as_str(), "graphics" | "compute" | "transfer") {
        eprintln!("unknown queue {queue}\n{USAGE}");
        std::process::exit(2);
    }
    let mib = mib.unwrap_or(256);
    let Some(bytes) = mib.checked_mul(1 << 20).filter(|&n| n != 0) else {
        eprintln!("MIB must name a nonzero copy size");
        std::process::exit(2);
    };
    let ctx = VkContext::create().expect("no Vulkan device");
    let supported = ctx.clock_write();
    println!("timestamp tag answered: {supported}");
    let selected = match queue.as_str() {
        "graphics" => ctx.graphics_queue(),
        "compute" if ctx.compute_queue().family() != ctx.graphics_queue().family() => {
            ctx.compute_queue()
        }
        "transfer"
            if ctx.transfer_queue().family() != ctx.compute_queue().family()
                && ctx.transfer_queue().family() != ctx.graphics_queue().family() =>
        {
            ctx.transfer_queue()
        }
        "compute" | "transfer" => {
            eprintln!("no dedicated {queue} queue is available");
            std::process::exit(2);
        }
        _ => unreachable!(),
    };
    println!(
        "{queue} queue family {}, index {}",
        selected.family(),
        selected.index()
    );
    if !supported {
        return;
    }
    let copy: PfnCmdCopyBuffer = unsafe {
        load_device_fn(
            ctx.inst.get_device_proc_addr,
            ctx.device,
            c"vkCmdCopyBuffer",
        )
    }
    .expect("no vkCmdCopyBuffer");
    let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT
        | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT
        | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
    let src = ctx
        .create_buffer(bytes, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, host, false)
        .expect("source buffer");
    let dst = ctx
        .create_buffer(bytes, VK_BUFFER_USAGE_TRANSFER_DST_BIT, host, false)
        .expect("destination buffer");
    let slots = ctx
        .create_buffer(
            4096,
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            host,
            true,
        )
        .expect("clock slots");
    unsafe { std::ptr::write_bytes(slots.mapped, 0xab, 32) };
    let region = VkBufferCopy {
        src_offset: 0,
        dst_offset: 0,
        size: bytes,
    };
    let started = Instant::now();
    let marker = VkBufferCopy {
        src_offset: 0,
        dst_offset: 32,
        size: 8,
    };
    let recorded = ctx.submit_one_shot(selected, |cmd| {
        ctx.cmd_write_clock(cmd, slots.device_address)?;
        unsafe { copy(cmd, src.buffer, dst.buffer, 1, &region) };
        ctx.cmd_write_clock(cmd, slots.device_address + 8)?;
        ctx.cmd_write_clock(cmd, slots.device_address + 16)?;
        // Give the clock buffer normal Vulkan command-buffer residency without
        // racing a shader fill over the timestamp slots.
        unsafe { copy(cmd, src.buffer, slots.buffer, 1, &marker) };
        Ok(())
    });
    let wall = started.elapsed();
    if let Err(why) = recorded {
        eprintln!("not written: {why}");
        std::process::exit(1);
    }
    let read = |k: usize| unsafe { slots.mapped.cast::<u64>().add(k).read_volatile() };
    let [a, b, c] = [read(0), read(1), read(2)];
    println!("slots {a:#x} {b:#x} {c:#x}");
    let sentinel = 0xabab_abab_abab_abab;
    if [a, b, c].contains(&sentinel) || a == 0 || a > b || b > c || read(3) != sentinel {
        eprintln!("timestamp write or ordering check failed");
        std::process::exit(1);
    }
    println!(
        "copy of {mib} MiB: {} ticks between the clock before and after it, {} between the two after it; submit to fence {:.3} ms",
        b.wrapping_sub(a) as i64,
        c.wrapping_sub(b) as i64,
        wall.as_secs_f64() * 1e3
    );
    for buffer in [src, dst, slots] {
        ctx.destroy_buffer_alloc(buffer);
    }
}
