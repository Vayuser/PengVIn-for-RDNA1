use std::ffi::{CStr, c_void};
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pengvin_gpu::vk::VkContext;
use pengvin_gpu::vk::ffi::{
    VK_NULL_HANDLE, VK_PIPELINE_COMPILE_REQUIRED,
    VK_PIPELINE_CREATE_FAIL_ON_PIPELINE_COMPILE_REQUIRED_BIT, VK_SHADER_STAGE_COMPUTE_BIT,
    VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
    VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
    VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
    VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, VK_SUCCESS, VkComputePipelineCreateInfo, VkDevice,
    VkPipeline, VkPipelineLayout, VkPipelineLayoutCreateInfo, VkPipelineShaderStageCreateInfo,
    VkResult, VkShaderModule, VkShaderModuleCreateInfo,
};

const VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_MODULE_IDENTIFIER_CREATE_INFO_EXT: u32 =
    1_000_462_002;
const VK_STRUCTURE_TYPE_SHADER_MODULE_IDENTIFIER_EXT: u32 = 1_000_462_003;

#[repr(C)]
struct VkShaderModuleIdentifier {
    s_type: u32,
    p_next: *mut c_void,
    identifier_size: u32,
    identifier: [u8; 32],
}

#[repr(C)]
struct VkPipelineShaderStageModuleIdentifierCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    identifier_size: u32,
    p_identifier: *const u8,
}

type PfnGetShaderModuleCreateInfoIdentifierEXT = unsafe extern "C" fn(
    VkDevice,
    *const VkShaderModuleCreateInfo,
    *mut VkShaderModuleIdentifier,
);

fn minimal_compute_spirv(nonce: u32) -> Vec<u32> {
    vec![
        0x0723_0203,
        0x0001_0300,
        0,
        8,
        0,
        (2 << 16) | 17,
        1, // OpCapability Shader
        (3 << 16) | 14,
        0,
        1, // OpMemoryModel Logical GLSL450
        (5 << 16) | 15,
        5,
        4,
        u32::from_le_bytes(*b"main"),
        0, // OpEntryPoint GLCompute %4 "main"
        (6 << 16) | 16,
        4,
        17,
        1,
        1,
        1, // OpExecutionMode %4 LocalSize 1 1 1
        (2 << 16) | 19,
        1, // OpTypeVoid %1
        (3 << 16) | 33,
        2,
        1, // OpTypeFunction %2 %1
        (4 << 16) | 21,
        6,
        32,
        0, // OpTypeInt %6 32 0
        (4 << 16) | 43,
        6,
        7,
        nonce, // OpConstant %6 %7 <nonce>
        (5 << 16) | 54,
        1,
        4,
        0,
        2, // OpFunction %1 None %2
        (2 << 16) | 248,
        5, // OpLabel %5
        (1 << 16) | 253, // OpReturn
        (1 << 16) | 56,  // OpFunctionEnd
    ]
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err(format!("odd hex length {}", s.len()));
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        let byte = u8::from_str_radix(&s[i..i + 2], 16)
            .map_err(|e| format!("bad hex at {i}: {e}"))?;
        out.push(byte);
    }
    Ok(out)
}

fn parse_u32_hex(s: &str) -> Result<u32, String> {
    let trimmed = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    u32::from_str_radix(trimmed, 16).map_err(|e| format!("bad hex u32 {s:?}: {e}"))
}

fn load_get_identifier(ctx: &VkContext) -> Option<PfnGetShaderModuleCreateInfoIdentifierEXT> {
    if !ctx.extensions.shader_module_identifier {
        return None;
    }
    let name: &CStr = c"vkGetShaderModuleCreateInfoIdentifierEXT";
    let ptr = unsafe { (ctx.inst.get_device_proc_addr)(ctx.device, name.as_ptr()) }?;
    Some(unsafe { std::mem::transmute::<unsafe extern "system" fn(), PfnGetShaderModuleCreateInfoIdentifierEXT>(ptr) })
}

fn make_empty_layout(ctx: &VkContext) -> Result<VkPipelineLayout, String> {
    let info = VkPipelineLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        setLayoutCount: 0,
        pSetLayouts: std::ptr::null(),
        pushConstantRangeCount: 0,
        pPushConstantRanges: std::ptr::null(),
    };
    let mut layout = VK_NULL_HANDLE;
    let res = unsafe {
        (ctx.dev.create_pipeline_layout)(ctx.device, &info, std::ptr::null(), &mut layout)
    };
    if res == VK_SUCCESS {
        Ok(layout)
    } else {
        Err(format!("vkCreatePipelineLayout failed ({res})"))
    }
}

fn make_module(ctx: &VkContext, words: &[u32]) -> Result<VkShaderModule, String> {
    let info = VkShaderModuleCreateInfo {
        sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        codeSize: std::mem::size_of_val(words),
        pCode: words.as_ptr(),
    };
    let mut module = VK_NULL_HANDLE;
    let res = unsafe {
        (ctx.dev.create_shader_module)(ctx.device, &info, std::ptr::null(), &mut module)
    };
    if res == VK_SUCCESS {
        Ok(module)
    } else {
        Err(format!("vkCreateShaderModule failed ({res})"))
    }
}

fn module_identifier(
    ctx: &VkContext,
    get: PfnGetShaderModuleCreateInfoIdentifierEXT,
    words: &[u32],
) -> Vec<u8> {
    let info = VkShaderModuleCreateInfo {
        sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        codeSize: std::mem::size_of_val(words),
        pCode: words.as_ptr(),
    };
    let mut out = VkShaderModuleIdentifier {
        s_type: VK_STRUCTURE_TYPE_SHADER_MODULE_IDENTIFIER_EXT,
        p_next: std::ptr::null_mut(),
        identifier_size: 0,
        identifier: [0; 32],
    };
    unsafe { get(ctx.device, &info, &mut out) };
    let len = (out.identifier_size as usize).min(out.identifier.len());
    out.identifier[..len].to_vec()
}

fn run_compute_pipeline(
    ctx: &VkContext,
    layout: VkPipelineLayout,
    module: VkShaderModule,
    id: Option<&[u8]>,
    probe_only: bool,
) -> (VkResult, u128) {
    let id_info = id.map(|bytes| VkPipelineShaderStageModuleIdentifierCreateInfo {
        s_type: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_MODULE_IDENTIFIER_CREATE_INFO_EXT,
        p_next: std::ptr::null(),
        identifier_size: bytes.len() as u32,
        p_identifier: bytes.as_ptr(),
    });
    let stage = VkPipelineShaderStageCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
        pNext: id_info
            .as_ref()
            .map_or(std::ptr::null(), |i| (&raw const *i).cast()),
        flags: 0,
        stage: VK_SHADER_STAGE_COMPUTE_BIT,
        module,
        pName: c"main".as_ptr(),
        pSpecializationInfo: std::ptr::null(),
    };
    let info = VkComputePipelineCreateInfo {
        sType: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: if probe_only {
            VK_PIPELINE_CREATE_FAIL_ON_PIPELINE_COMPILE_REQUIRED_BIT
        } else {
            0
        },
        stage,
        layout,
        basePipelineHandle: VK_NULL_HANDLE,
        basePipelineIndex: -1,
    };
    let mut pipeline: VkPipeline = VK_NULL_HANDLE;
    let t0 = Instant::now();
    let res = unsafe {
        (ctx.dev.create_compute_pipelines)(
            ctx.device,
            VK_NULL_HANDLE,
            1,
            &info,
            std::ptr::null(),
            &mut pipeline,
        )
    };
    let elapsed_us = t0.elapsed().as_micros();
    if pipeline != VK_NULL_HANDLE {
        unsafe { (ctx.dev.destroy_pipeline)(ctx.device, pipeline, std::ptr::null()) };
    }
    (res, elapsed_us)
}

fn status_label(res: VkResult) -> &'static str {
    match res {
        VK_SUCCESS => "HIT",
        VK_PIPELINE_COMPILE_REQUIRED => "MISS(COMPILE_REQUIRED)",
        _ => "ERR",
    }
}

fn child_compile(nonce_spv: u32, nonce_id: u32) -> Result<(), String> {
    let ctx = VkContext::global().map_err(|e| format!("VkContext::global: {e}"))?;
    let layout = make_empty_layout(ctx)?;
    let get_id = load_get_identifier(ctx);

    let spv_words = minimal_compute_spirv(nonce_spv);
    let spv_mod = make_module(ctx, &spv_words)?;
    let (pre_spv, pre_spv_us) = run_compute_pipeline(ctx, layout, spv_mod, None, true);
    let (comp_spv, comp_spv_us) = run_compute_pipeline(ctx, layout, spv_mod, None, false);
    let (same_spv, same_spv_us) = run_compute_pipeline(ctx, layout, spv_mod, None, true);
    unsafe { (ctx.dev.destroy_shader_module)(ctx.device, spv_mod, std::ptr::null()) };

    let id_words = minimal_compute_spirv(nonce_id);
    let id_mod = make_module(ctx, &id_words)?;
    let (comp_id, comp_id_us) = run_compute_pipeline(ctx, layout, id_mod, None, false);
    unsafe { (ctx.dev.destroy_shader_module)(ctx.device, id_mod, std::ptr::null()) };

    let (id_hex, same_id_res, same_id_us) = if let Some(get) = get_id {
        let id = module_identifier(ctx, get, &id_words);
        let (res, us) = run_compute_pipeline(ctx, layout, VK_NULL_HANDLE, Some(&id), true);
        (hex_encode(&id), Some(res), us)
    } else {
        (String::new(), None, 0)
    };

    unsafe { (ctx.dev.destroy_pipeline_layout)(ctx.device, layout, std::ptr::null()) };

    println!("device={}", ctx.device_name);
    println!("driver_id={}", ctx.driver_id);
    println!("shader_module_identifier={}", get_id.is_some());
    println!("pre_probe_spv={} ({pre_spv}) {pre_spv_us}us", status_label(pre_spv));
    println!("compile_spv={} ({comp_spv}) {comp_spv_us}us", status_label(comp_spv));
    println!("same_proc_probe_spv={} ({same_spv}) {same_spv_us}us", status_label(same_spv));
    println!("compile_id={} ({comp_id}) {comp_id_us}us", status_label(comp_id));
    if let Some(res) = same_id_res {
        println!("same_proc_probe_id={} ({res}) {same_id_us}us", status_label(res));
    } else {
        println!("same_proc_probe_id=UNSUPPORTED");
    }
    println!("module_id={id_hex}");
    Ok(())
}

fn child_probe(nonce_spv: u32, id_hex: &str) -> Result<(), String> {
    let ctx = VkContext::global().map_err(|e| format!("VkContext::global: {e}"))?;
    let layout = make_empty_layout(ctx)?;

    // Probe the identifier arm FIRST (no SPIR-V ever given for nonce_id in this process).
    if id_hex.is_empty() {
        println!("cross_proc_probe_id=UNSUPPORTED");
    } else {
        let id = hex_decode(id_hex)?;
        let (res, us) = run_compute_pipeline(ctx, layout, VK_NULL_HANDLE, Some(&id), true);
        println!("cross_proc_probe_id={} ({res}) {us}us", status_label(res));
    }

    let spv_words = minimal_compute_spirv(nonce_spv);
    let spv_mod = make_module(ctx, &spv_words)?;
    let (res, us) = run_compute_pipeline(ctx, layout, spv_mod, None, true);
    unsafe { (ctx.dev.destroy_shader_module)(ctx.device, spv_mod, std::ptr::null()) };
    println!("cross_proc_probe_spv={} ({res}) {us}us", status_label(res));

    unsafe { (ctx.dev.destroy_pipeline_layout)(ctx.device, layout, std::ptr::null()) };
    Ok(())
}

struct ArmSpec<'a> {
    name: &'a str,
    disk_cache: &'a str,
    readonly: bool,
    nonce_base: u32,
}

fn count_dir_entries(dir: &std::path::Path) -> usize {
    fn walk(p: &std::path::Path) -> usize {
        let Ok(rd) = std::fs::read_dir(p) else {
            return 0;
        };
        let mut n = 0;
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                n += walk(&path);
            } else {
                n += 1;
            }
        }
        n
    }
    walk(dir)
}

struct RestorePerms(std::path::PathBuf);

impl Drop for RestorePerms {
    fn drop(&mut self) {
        if let Ok(meta) = std::fs::metadata(&self.0) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            let _ = std::fs::set_permissions(&self.0, perms);
        }
    }
}

fn kv_value<'a>(stdout: &'a str, key: &str) -> Option<&'a str> {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(key).and_then(|rest| rest.strip_prefix('=')))
}

fn check_status(arm: &str, field: &str, actual: &str, expect_hit: bool) -> Result<(), String> {
    if actual.starts_with("ERR") {
        return Err(format!("arm {arm}: {field} returned Vulkan error: {actual}"));
    }
    let ok = if expect_hit {
        actual.starts_with("HIT")
    } else {
        actual.starts_with("MISS")
    };
    if !ok {
        let want = if expect_hit { "HIT" } else { "MISS" };
        return Err(format!("arm {arm}: expected {field}={want}, got {actual}"));
    }
    Ok(())
}

fn run_arm(exe: &std::path::Path, root: &std::path::Path, arm: &ArmSpec<'_>) -> Result<(), String> {
    const VK_DRIVER_ID_NVIDIA_PROPRIETARY: u32 = 4;

    let cache_dir = root.join(arm.name);
    std::fs::create_dir_all(&cache_dir).map_err(|e| format!("create {}: {e}", arm.name))?;
    let _restore = if arm.readonly {
        let mut perms = std::fs::metadata(&cache_dir)
            .map_err(|e| format!("stat {}: {e}", arm.name))?
            .permissions();
        perms.set_mode(0o555);
        std::fs::set_permissions(&cache_dir, perms)
            .map_err(|e| format!("chmod {}: {e}", arm.name))?;
        Some(RestorePerms(cache_dir.clone()))
    } else {
        None
    };

    let nonce_spv = arm.nonce_base;
    let nonce_id = arm.nonce_base ^ 0x5a5a_5a5a;

    let compile_out = Command::new(exe)
        .args([
            "--child-compile",
            &format!("{nonce_spv:08x}"),
            &format!("{nonce_id:08x}"),
        ])
        .env("__GL_SHADER_DISK_CACHE", arm.disk_cache)
        .env("__GL_SHADER_DISK_CACHE_PATH", &cache_dir)
        .env("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP", "1")
        .output()
        .map_err(|e| format!("spawn compile child: {e}"))?;
    if !compile_out.status.success() {
        return Err(format!(
            "arm {} compile child failed ({:?}): {}",
            arm.name,
            compile_out.status,
            String::from_utf8_lossy(&compile_out.stderr)
        ));
    }
    let compile_stdout = String::from_utf8_lossy(&compile_out.stdout);
    let id_hex = kv_value(&compile_stdout, "module_id").unwrap_or("").to_owned();
    let driver_id: u32 = kv_value(&compile_stdout, "driver_id")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let has_id = kv_value(&compile_stdout, "shader_module_identifier") == Some("true");

    println!("=== Arm: {} (__GL_SHADER_DISK_CACHE={}, readonly={}) ===", arm.name, arm.disk_cache, arm.readonly);
    for line in compile_stdout.lines() {
        println!("  [compile] {line}");
    }
    println!("  [disk] files_in_cache_dir={}", count_dir_entries(&cache_dir));

    let probe_out = Command::new(exe)
        .args([
            "--child-probe",
            &format!("{nonce_spv:08x}"),
            &id_hex,
        ])
        .env("__GL_SHADER_DISK_CACHE", arm.disk_cache)
        .env("__GL_SHADER_DISK_CACHE_PATH", &cache_dir)
        .env("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP", "1")
        .output()
        .map_err(|e| format!("spawn probe child: {e}"))?;
    if !probe_out.status.success() {
        return Err(format!(
            "arm {} probe child failed ({:?}): {}",
            arm.name,
            probe_out.status,
            String::from_utf8_lossy(&probe_out.stderr)
        ));
    }
    let probe_stdout = String::from_utf8_lossy(&probe_out.stdout);
    for line in probe_stdout.lines() {
        println!("  [probe]   {line}");
    }

    for (src, fields) in [
        (
            compile_stdout.as_ref(),
            &["pre_probe_spv", "compile_spv", "same_proc_probe_spv", "compile_id", "same_proc_probe_id"][..],
        ),
        (probe_stdout.as_ref(), &["cross_proc_probe_id", "cross_proc_probe_spv"][..]),
    ] {
        for &field in fields {
            if let Some(val) = kv_value(src, field)
                && val.starts_with("ERR")
            {
                return Err(format!("arm {}: {field} returned Vulkan error: {val}", arm.name));
            }
        }
    }

    if driver_id != VK_DRIVER_ID_NVIDIA_PROPRIETARY {
        println!(
            "  [check]   skipped HIT/MISS assertions: driver_id={driver_id} does not use __GL_SHADER_DISK_CACHE*"
        );
        return Ok(());
    }
    if arm.readonly && std::fs::File::create(cache_dir.join(".write-check")).is_ok() {
        let _ = std::fs::remove_file(cache_dir.join(".write-check"));
        println!("  [check]   skipped readonly MISS assertion: current user bypasses 0555 permissions");
        return Ok(());
    }

    let expect_hit = arm.disk_cache == "1" && !arm.readonly;
    for (src, field) in [
        (compile_stdout.as_ref(), "same_proc_probe_spv"),
        (probe_stdout.as_ref(), "cross_proc_probe_spv"),
    ] {
        let actual = kv_value(src, field)
            .ok_or_else(|| format!("arm {}: missing {field} in child output", arm.name))?;
        check_status(arm.name, field, actual, expect_hit)?;
    }
    if has_id {
        for (src, field) in [
            (compile_stdout.as_ref(), "same_proc_probe_id"),
            (probe_stdout.as_ref(), "cross_proc_probe_id"),
        ] {
            let actual = kv_value(src, field)
                .ok_or_else(|| format!("arm {}: missing {field} in child output", arm.name))?;
            check_status(arm.name, field, actual, expect_hit)?;
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(mode) = args.first().map(String::as_str) {
        match mode {
            "--child-compile" => {
                if args.len() != 3 {
                    eprintln!("usage: --child-compile <nonce_spv_hex> <nonce_id_hex>");
                    std::process::exit(2);
                }
                let n_spv = parse_u32_hex(&args[1]).unwrap_or_else(|e| {
                    eprintln!("{e}");
                    std::process::exit(2);
                });
                let n_id = parse_u32_hex(&args[2]).unwrap_or_else(|e| {
                    eprintln!("{e}");
                    std::process::exit(2);
                });
                if let Err(e) = child_compile(n_spv, n_id) {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
                return;
            }
            "--child-probe" => {
                if args.len() != 3 {
                    eprintln!("usage: --child-probe <nonce_spv_hex> <id_hex>");
                    std::process::exit(2);
                }
                let n_spv = parse_u32_hex(&args[1]).unwrap_or_else(|e| {
                    eprintln!("{e}");
                    std::process::exit(2);
                });
                if let Err(e) = child_probe(n_spv, &args[2]) {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
                return;
            }
            _ => {}
        }
    }

    let base_nonce = if args.len() == 2 && args[0] == "--nonce" {
        parse_u32_hex(&args[1]).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(2);
        })
    } else if args.is_empty() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        ((nanos as u32) ^ std::process::id().wrapping_mul(0x85eb_ca6b)).max(1)
    } else {
        eprintln!("usage: pipeline_cache_probe [--nonce 0xHEX]");
        std::process::exit(2);
    };

    let exe = std::env::current_exe().expect("current_exe");
    let root = std::env::temp_dir().join(format!(
        "pengvin-pipeline-cache-probe-{}-{base_nonce:08x}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("create temp probe root");

    let arms = [
        ArmSpec {
            name: "disk_cache_on",
            disk_cache: "1",
            readonly: false,
            nonce_base: base_nonce ^ 0x1111_0001,
        },
        ArmSpec {
            name: "disk_cache_off",
            disk_cache: "0",
            readonly: false,
            nonce_base: base_nonce ^ 0x2222_0002,
        },
        ArmSpec {
            name: "disk_cache_readonly",
            disk_cache: "1",
            readonly: true,
            nonce_base: base_nonce ^ 0x3333_0003,
        },
    ];

    let mut failed = false;
    for arm in &arms {
        if let Err(e) = run_arm(&exe, &root, arm) {
            eprintln!("ERROR: {e}");
            failed = true;
        }
    }
    let _ = std::fs::remove_dir_all(&root);
    if failed {
        std::process::exit(1);
    }
}
