use pengvin_gpu::{
    d3d12x::encode_typed_buffer_vsharp,
    vk::{VkContext, harness::Runner},
};
use pengvin_shader::{ShaderOptions, ShaderStage, translate_gfx10_to_spirv};

const INPUT: u64 = 0x10_0000_0000;
const DEST: u64 = INPUT + 0x20_0000;
const AUDIT: u64 = DEST + 0x20_0000;
const RECORDS: u32 = 65536;
const LANES: u32 = 32;
const GUARD: usize = 4096;
const FILL: u8 = 0xa7;

fn fixture(components: u32, typed32: bool, wide_store: bool) -> Vec<u8> {
    let packed = components == 4;
    let mut words = vec![
        0xd51a_0003u32,
        0x0200_2085, // v_lshlrev_b32_e64 v3, 5, s16 (workgroup x)
        0x4a06_0103, // v_add_nc_u32 v3, v3, v0 (global thread index)
        if packed {
            0xe20c_2000
        } else if typed32 {
            0xe000_2000
        } else {
            0xe200_2000
        },
        0x8001_0803,                                    // typed load into v8[:v9]
        if packed { 0x3418_0683 } else { 0x3418_0682 }, // audit offset index*8 or index*4
        0x4a18_180c,                                    // v_add_nc_u32 v12, s12, v12
        0x7e1a_020d,                                    // v_mov_b32 v13, s13
        if packed { 0xdc74_8000 } else { 0xdc70_8000 },
        0x007d_080c, // global_store_dword[x2]
    ];
    if wide_store && !packed {
        words.extend([0xd711_0008, 0x0202_1108, 0x7e12_0308]);
    }
    words.extend([
        if wide_store { 0xe21c_2000 } else { 0xe210_2000 },
        0x8002_0803,
        0xbf81_0000,
    ]);
    words.into_iter().flat_map(u32::to_le_bytes).collect()
}

fn check(
    runner: &Runner,
    scenario: u64,
    dxgi: u32,
    components: u32,
    typed32: bool,
    wide_store: bool,
) {
    let shift = 0x80_0000 * scenario;
    let (src_base, dst_base, audit_base) = (INPUT + shift, DEST + shift, AUDIT + shift);
    let stride = components * 2;
    let audit_stride = if components == 4 { 8 } else { 4 };
    let input_len = (RECORDS * stride) as usize;
    let audit_len = (RECORDS * audit_stride) as usize;
    let mut input = vec![FILL; input_len + GUARD];
    for (i, record) in input[..input_len]
        .chunks_exact_mut(stride as usize)
        .enumerate()
    {
        for (c, out) in record.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let word = (i as u16)
                .wrapping_mul(2 * c as u16 + 1)
                .wrapping_add(0x3479u16.wrapping_mul(c as u16));
            out.copy_from_slice(&word.to_le_bytes());
        }
    }
    runner
        .place(&[
            (src_base, input.clone()),
            (dst_base, vec![FILL; input_len + GUARD]),
            (audit_base, vec![FILL; audit_len + GUARD]),
        ])
        .unwrap();
    let mut push = [0u32; 64];
    for (reg, base) in [(4, src_base), (8, dst_base)] {
        // D3D's default component mapping, as used by real typed table descriptors.
        push[reg..reg + 4].copy_from_slice(&encode_typed_buffer_vsharp(
            base, RECORDS, stride, dxgi, 0x1688,
        ));
    }
    (push[12], push[13]) = (audit_base as u32, (audit_base >> 32) as u32);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [LANES, 1, 1],
        user_sgpr_count: 16,
        compute_rsrc2: (16 << 1) | (1 << 7),
        target: runner.context().host().shader_facts.target(pengvin_shader::HostGfx::Gfx10_3),
        ..ShaderOptions::default()
    };
    let code = fixture(components, typed32, wide_store);
    let compiled = translate_gfx10_to_spirv(&code, &opts).expect("D16 shader");
    let pipeline = runner
        .pipeline(&compiled.words, false)
        .expect("D16 pipeline");
    runner
        .dispatch_title(pipeline, &push, [RECORDS / LANES + 1, 1, 1])
        .unwrap();
    runner.destroy(pipeline);
    let dest = unsafe { std::slice::from_raw_parts(dst_base as *const u8, input_len + GUARD) };
    let audit = unsafe { std::slice::from_raw_parts(audit_base as *const u8, audit_len + GUARD) };
    let load_wrong = input[..input_len]
        .as_chunks::<2>().0.iter()
        .zip(
            audit[..audit_len]
                .chunks_exact(audit_stride as usize)
                .flat_map(|record| record[..stride as usize].as_chunks::<2>().0),
        )
        .filter(|(expected, actual)| expected != actual)
        .count();
    let store_wrong = input[..input_len]
        .as_chunks::<2>().0.iter()
        .zip(dest[..input_len].as_chunks::<2>().0)
        .filter(|(expected, actual)| expected != actual)
        .count();
    let oob_load_wrong = audit[audit_len..audit_len + (LANES * audit_stride) as usize]
        .chunks_exact(audit_stride as usize)
        .flat_map(|record| record[..stride as usize].as_chunks::<2>().0)
        .filter(|word| **word != [0u8, 0])
        .count();
    let oob_store_wrong = dest[input_len..]
        .iter()
        .filter(|&&byte| byte != FILL)
        .count();
    let dword_high_errors = if typed32 {
        audit[..audit_len]
            .as_chunks::<4>().0.iter()
            .filter(|word| word[2] != 0 || word[3] != 0)
            .count()
    } else {
        0
    };
    println!(
        "DXGI {dxgi}, V# word3 {:08x}, {components} components, 32-bit load {typed32}, XYZW store {wide_store}: {load_wrong} load errors, {store_wrong} store errors across {} half values, {dword_high_errors} expanded high-half errors, {oob_load_wrong} out-of-range nonzero results, {oob_store_wrong} guard bytes written",
        push[7],
        RECORDS * components
    );
    assert_eq!(
        (
            load_wrong,
            store_wrong,
            dword_high_errors,
            oob_load_wrong,
            oob_store_wrong
        ),
        (0, 0, 0, 0, 0)
    );
}

fn main() {
    let ctx = VkContext::global().expect("Vulkan graphics device");
    let runner = Runner::new(ctx).unwrap();
    runner.declare((4 << 20, 1 << 37)).unwrap();
    for (scenario, dxgi, components, typed32, wide_store) in [
        (0, 57, 1, false, false),
        (1, 12, 4, false, true),
        (2, 57, 1, false, true),
        (3, 57, 1, true, false),
    ] {
        check(&runner, scenario, dxgi, components, typed32, wide_store);
    }
}
