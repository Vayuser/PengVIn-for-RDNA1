use std::{fs, path::PathBuf};
use pengvin_gpu::vk::{VkContext, harness::Runner};
use pengvin_shader::{ShaderOptions, ShaderStage, translate_gfx10_to_spirv};

const INPUT: u64 = 0x10_0000_0000;
const OUTPUT: u64 = INPUT + 0x0040_0000;
const BYTES: usize = 8192;

fn rows(mask: u32, signed: bool) -> Vec<u8> {
    let scale = if signed { mask >> 1 } else { mask };
    let bound = if signed { -1.0 } else { 0.0 };
    let mut bits = vec![
        0,
        1,
        0x8000_0000,
        0x8000_0001,
        0x7f80_0000,
        0xff80_0000,
        0x7f80_0001,
        0xffc0_0000,
        0.3f32.to_bits(),
        0.5f32.to_bits(),
        (-0.3f32).to_bits(),
        (-0.5f32).to_bits(),
        1.0f32.to_bits(),
        (-1.0f32).to_bits(),
    ];
    for k in (0..scale).step_by((scale / 127).max(1) as usize) {
        let x = ((f64::from(k) + 0.5) / f64::from(scale)) as f32;
        for u in (x.to_bits() - 1)..=(x.to_bits() + 1) {
            bits.push(u);
            if signed {
                bits.push(u | 0x8000_0000);
            }
        }
    }
    bits.into_iter()
        .flat_map(|u| {
            let f = f32::from_bits(u);
            let clamped = if f.is_nan() { 0.0 } else { f.clamp(bound, 1.0) };
            let expected = (f64::from(clamped) * f64::from(scale)).round() as i32 as u32 & mask;
            [u, expected].into_iter().flat_map(u32::to_le_bytes)
        })
        .collect()
}

fn code(fmt: u32, static_format: bool) -> Vec<u8> {
    let writ = if static_format {
        0xe804_2000u32 | fmt << 19
    } else {
        0xe010_2000
    };
    [
        0xd51a_0003,
        0x0200_2085, // v_lshlrev_b32_e64 v3, 5, s16
        0x4a06_0103, // v_add_nc_u32 v3, v3, v0
        0x3418_0682, // v_lshlrev_b32 v12, 2, v3
        0x4a18_1808, // v_add_nc_u32 v12, s8, v12
        0x7e1a_0209, // v_mov_b32 v13, s9
        0xdc30_8000,
        0x087d_000c, // global_load_dword v8, v[12:13], off
        writ,
        0x8001_0803, // [t]buffer_store_format_x v8, v3, s[4:7], 0 idxen
        0xbf81_0000,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect()
}

fn main() {
    let dir = std::env::args_os().nth(1).map(PathBuf::from);
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    runner.declare((1 << 22, 1 << 37)).unwrap();
    runner
        .place(&[(INPUT, vec![0; BYTES]), (OUTPUT, vec![0; BYTES])])
        .unwrap();
    let mut errors = 0;
    for (name, fmt, len, comps_mask) in [
        ("unorm16", 7, 2usize, 0xffffu32),
        ("snorm16", 8, 2, 0xffff),
        ("unorm8", 1, 1, 0xff),
        ("snorm8", 2, 1, 0xff),
        ("unorm10", 50, 4, 0x3ff),
    ] {
        let rows = dir.as_ref().map_or_else(
            || rows(comps_mask, name.starts_with("snorm")),
            |p| fs::read(p.join(format!("{fmt}.bin"))).unwrap(),
        );
        let n = rows.len() / 8;
        assert!(n > 0 && rows.len().is_multiple_of(8) && 4 * n.next_multiple_of(32) <= BYTES);
        for static_format in [false, true] {
            unsafe {
                std::ptr::write_bytes(OUTPUT as *mut u8, 0xa7, BYTES);
            }
            for (i, row) in rows.as_chunks::<8>().0.iter().enumerate() {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        row.as_ptr(),
                        (INPUT + 4 * i as u64) as *mut u8,
                        4,
                    );
                }
            }
            let mut push = [0u32; 64];
            push[4..10].copy_from_slice(&[
                OUTPUT as u32,
                (OUTPUT >> 32) as u32 | ((len as u32) << 16),
                n as u32,
                0x1100_0fac | (fmt << 12),
                INPUT as u32,
                (INPUT >> 32) as u32,
            ]);
            let opt = ShaderOptions {
                stage: ShaderStage::Compute,
                wave64: false,
                workgroup_size: [32, 1, 1],
                user_sgpr_count: 16,
                compute_rsrc2: (16 << 1) | (1 << 7),
                target: ctx.host().shader_facts.target(pengvin_shader::HostGfx::Gfx10_3),
                ..ShaderOptions::default()
            };
            let shader = translate_gfx10_to_spirv(&code(fmt, static_format), &opt).unwrap();
            let pipeline = runner.pipeline(&shader.words, false).unwrap();
            runner
                .dispatch_title(pipeline, &push, [n.div_ceil(32) as u32, 1, 1])
                .unwrap();
            runner.destroy(pipeline);
            let out = unsafe { std::slice::from_raw_parts(OUTPUT as *const u8, BYTES) };
            let mut wrong = Vec::new();
            for (src, dest) in rows.as_chunks::<8>().0.iter().zip(out[..len * n].chunks_exact(len)) {
                let (value, expected) = (
                    u32::from_le_bytes(src[..4].try_into().unwrap()),
                    u32::from_le_bytes(src[4..8].try_into().unwrap()),
                );
                let mut raw = [0u8; 4];
                raw[..len].copy_from_slice(dest);
                let actual = u32::from_le_bytes(raw) & comps_mask;
                if actual != expected {
                    wrong.push((value, actual, expected));
                }
            }
            assert!(out[len * n..].iter().all(|&b| b == 0xa7));
            errors += wrong.len();
            println!(
                "{name} {} {}/{} first {:?}",
                if static_format { "MTBUF" } else { "MUBUF" },
                wrong.len(),
                n,
                wrong.get(..wrong.len().min(4)).unwrap()
            );
        }
    }
    assert_eq!(errors, 0);
}
