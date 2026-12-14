use pengvin_gpu::vk::{VkContext, harness::Runner};
use pengvin_shader::{ShaderOptions, translate_gfx10_to_spirv};

// Synthetic GFX1030 fixture, assembled with llvm-mc -mcpu=gfx1030 -mattr=+wavefrontsize64.
const CODE: &[u32] = &[
    0x34180283, 0x38181900, 0xd51a000d, 0x02000e86, 0x38181b0c, 0xbe8c0400, 0xbe8e0402, 0x900a8207,
    0x7e04020a, 0xe0002000, 0x80030202, 0x8f0b8307, 0x870b880b, 0x8f148207, 0x4a00000b, 0x87148814,
    0x4a020214, 0x7e060e05, 0x7e0c0e04, 0xbf8c3f70, 0x4a0800f9, 0x06040602, 0x4a0a02f9, 0x06050602,
    0x7d860906, 0xd4c3000a, 0x02020b03, 0x8dfe0a6a, 0xbf880008, 0x340a0a90, 0x38080b04, 0x34181882,
    0x4a1818ff, 0x00002000, 0x7e1a0290, 0xdc708000, 0x007d040c, 0xbf810000,
];
/*
.text
// Save an independent group/lane witness before the title modifies v0/v1.
v_lshlrev_b32 v12, 3, v1
v_or_b32 v12, v0, v12
v_lshlrev_b32 v13, 6, s7
v_or_b32 v12, v12, v13
// s[0:3] receives the tile-list descriptor, s4/s5 receive float bounds.
s_mov_b64 s[12:13], s[0:1]
s_mov_b64 s[14:15], s[2:3]
s_lshr_b32 s10, s7, 2
v_mov_b32 v2, s10
buffer_load_format_x v2, v2, s[12:15], 0 idxen
s_lshl_b32 s11, s7, 3
s_and_b32 s11, s11, 8
s_lshl_b32 s20, s7, 2
v_add_nc_u32 v0, s11, v0
s_and_b32 s20, s20, 8
v_add_nc_u32 v1, s20, v1
v_cvt_u32_f32 v3, s5
v_cvt_u32_f32 v6, s4
s_waitcnt vmcnt(0)
v_add_nc_u32_sdwa v4, v2, v0 dst_sel:DWORD dst_unused:UNUSED_PAD src0_sel:WORD_0 src1_sel:DWORD
v_add_nc_u32_sdwa v5, v2, v1 dst_sel:DWORD dst_unused:UNUSED_PAD src0_sel:WORD_1 src1_sel:DWORD
v_cmp_le_u32 vcc, v6, v4
v_cmp_le_u32 s[10:11], v3, v5
s_nor_b64 exec, vcc, s[10:11]
s_cbranch_execz .Lend
// Each surviving lane writes its packed coordinate to its own output slot.
v_lshlrev_b32 v5, 16, v5
v_or_b32 v4, v4, v5
v_lshlrev_b32 v12, 2, v12
v_add_nc_u32 v12, 0x2000, v12
v_mov_b32 v13, 0x10
global_store_dword v[12:13], v4, off
.Lend:
s_endpgm
*/

const INPUT: u64 = 0x10_0000_1000;
const OUTPUT: u64 = INPUT + 4096;
const SENTINEL: u32 = u32::MAX;
const ORIGINS: [(u32, u32); 2] = [(2, 4), (31, 17)];
const WIDTH: u32 = 43;
const HEIGHT: u32 = 29;

fn main() {
    let mut expected = [SENTINEL; 512];
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            for (tile, &(ox, oy)) in ORIGINS.iter().enumerate() {
                if (ox..ox + 16).contains(&x) && (oy..oy + 16).contains(&y) {
                    let (dx, dy) = (x - ox, y - oy);
                    let quadrant = dx / 8 + 2 * (dy / 8);
                    let lane = dx % 8 + 8 * (dy % 8);
                    let slot = (4 * tile + quadrant as usize) * 64 + lane as usize;
                    assert_eq!(expected[slot], SENTINEL);
                    expected[slot] = (y << 16) | x;
                }
            }
        }
    }
    assert_eq!(expected.iter().filter(|&&x| x != SENTINEL).count(), 400);
    let offline = std::env::args().any(|a| a == "--offline");
    let target = if offline {
        Default::default()
    } else {
        VkContext::global().unwrap().host().shader_facts.target(pengvin_shader::HostGfx::Gfx10_3)
    };
    let options = ShaderOptions {
        target,
        workgroup_size: [8, 8, 1],
        wave64: true,
        vgprs: 16,
        user_sgpr_count: 7,
        compute_rsrc2: (7 << 1) | (1 << 7) | (1 << 11),
        ..Default::default()
    };
    let code: Vec<u8> = CODE.iter().flat_map(|w| w.to_le_bytes()).collect();
    let compiled =
        translate_gfx10_to_spirv(&code, &options).expect("translate synthetic tile shader");
    if offline {
        println!(
            "CPU map: 400 covered, 112 clipped. Translated {} SPIR-V words.",
            compiled.words.len()
        );
        return;
    }
    let ctx = VkContext::global().unwrap();
    println!("Adapter: {}", ctx.device_name);
    let runner = Runner::new(ctx).unwrap();
    runner.declare((4 << 20, 1 << 37)).unwrap();
    let mut input = vec![0; 4096];
    for (i, &(ox, oy)) in ORIGINS.iter().enumerate() {
        input[4 * i..4 * i + 4].copy_from_slice(&((oy << 16) | ox).to_le_bytes());
    }
    runner
        .place(&[(INPUT, input), (OUTPUT, vec![0xff; 4096])])
        .unwrap();
    let mut push = [0u32; 64];
    push[..6].copy_from_slice(&[
        INPUT as u32,
        (INPUT >> 32) as u32 | 4 << 16,
        2,
        0xfac | 20 << 12 | 1 << 24 | 1 << 28,
        (WIDTH as f32).to_bits(),
        (HEIGHT as f32).to_bits(),
    ]);
    let pipeline = runner.pipeline(&compiled.words, true).unwrap();
    runner.dispatch_title(pipeline, &push, [8, 1, 1]).unwrap();
    runner.destroy(pipeline);
    let actual = unsafe { std::slice::from_raw_parts(OUTPUT as *const u32, 1024) };
    let mut errors = 0;
    for (slot, (&got, want)) in actual
        .iter()
        .zip(expected.into_iter().chain(std::iter::repeat(SENTINEL)))
        .enumerate()
    {
        if got != want {
            if errors < 12 {
                eprintln!(
                    "group {} lane {} expected {want:08x} got {got:08x}",
                    slot / 64,
                    slot % 64
                );
            }
            errors += 1;
        }
    }
    assert_eq!(
        errors, 0,
        "mismatching coordinate, missing lane, unexpected lane, or guard overwrite"
    );
    println!("PASS: 400 exact coordinates, 112 clipped lanes, 512 guard words.");
}
