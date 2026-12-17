//! Merged compute programs ([`pengvin_shader::merge`]) run as each of their programs.

use pengvin_shader::gfx10::exec::{Program, Wave};
use pengvin_shader::harness::asm::{Arg, Mods, assemble, program};
use pengvin_shader::harness::{Layout, Mode, PUSH_BUDGET, PUSH_HIGH, PUSH_IN, PUSH_LOW, PUSH_OUT, PUSH_TRASH, Record};
use pengvin_shader::spirv::VARIANT;
use pengvin_shader::{ShaderOptions, ShaderStage, Variants, translate_gfx10_to_spirv};

use super::context::{VkBufferAlloc, VkContext};
use super::ffi::VkPipeline;
use super::harness::Runner;

const LANES: usize = 32;
const VGPRS: u8 = 6;

#[expect(
    clippy::mut_from_ref,
    reason = "returns a slice over the GPU-mapped raw pointer inside VkBufferAlloc"
)]
fn words(buffer: &VkBufferAlloc, dwords: usize) -> &mut [u32] {
    unsafe { std::slice::from_raw_parts_mut(buffer.mapped.cast::<u32>(), dwords) }
}

/// `code` translated and built on the device.
fn build(runner: &Runner, code: &[u8], variants: Option<Variants>) -> VkPipeline {
    let target = runner.context().host().base_target();
    let lanes = super::host::wave_lanes(false, target.wave64);
    assert_eq!(lanes as usize, LANES);
    let options = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        vgprs: 16,
        workgroup_size: [LANES as u32, 1, 1],
        target,
        harness: Some(Mode { trace: false, block: None, loads: None }),
        variants,
        ..ShaderOptions::default()
    };
    let spirv = translate_gfx10_to_spirv(code, &options).expect("translated").words;
    runner.pipeline_for_target(&spirv, false, &target).expect("pipeline")
}

/// Every lane's v0..v5 after `pipeline`, built from `code`, runs on the device, v1 and v2 set
/// per lane beforehand and push-constant word [`VARIANT`] holding `variant`.
fn run(runner: &Runner, pipeline: VkPipeline, code: &[u8], variant: u32) -> Vec<[u32; VGPRS as usize]> {
    let layout = Layout::of(&Program::new(code, false).expect("decoded").with_vgprs(16));
    let mut wave = Wave::new(0);
    wave.s[126] = u32::MAX;
    for lane in 0..LANES {
        wave.v[1][lane] = 0x1234_5678 ^ (lane as u32 * 0x0101_0101);
        wave.v[2][lane] = 0x0F0F_0F0F + lane as u32 * 977;
    }
    let state = layout.input(&wave);
    let (input, output, trash) = (
        runner.buffer(4 * state.len()).expect("input"),
        runner.buffer(4 * layout.out_dwords()).expect("output"),
        runner.buffer(4096).expect("trash"),
    );
    words(&input, state.len()).copy_from_slice(&state);
    words(&output, layout.out_dwords()).fill(0);
    let mut push = [0u32; 64];
    for (at, value) in [
        (PUSH_IN, input.device_address),
        (PUSH_OUT, output.device_address),
        (PUSH_LOW, trash.device_address),
        (PUSH_HIGH, trash.device_address + 4096),
        (PUSH_TRASH, trash.device_address),
    ] {
        push[at as usize] = value as u32;
        push[at as usize + 1] = (value >> 32) as u32;
    }
    push[PUSH_BUDGET as usize] = 4096;
    push[VARIANT as usize] = variant;
    runner.dispatch_title(pipeline, &push, [1, 1, 1]).expect("dispatched");
    let record = Record { layout: &layout, words: &words(&output, layout.out_dwords())[..] };
    let lanes = (0..LANES)
        .map(|lane| std::array::from_fn(|reg| record.vector(lane, reg as u8).unwrap_or(wave.v[reg][lane])))
        .collect();
    for buffer in [input, output, trash] {
        runner.context().destroy_buffer_alloc(buffer);
    }
    lanes
}

#[test]
#[ignore = "hardware: compute subgroups of 32 lanes"]
fn a_merged_program_computes_what_each_of_its_programs_does() {
    // Arrange: two programs that differ in one instruction, the second with one more.
    let valu = |name: &str, dst: u8, a: u8, b: u8| {
        assemble(name, Some(Arg::V(dst)), &[Arg::V(a), Arg::V(b)], Mods::default()).expect(name)
    };
    let first = program(&[valu("v_xor_b32", 3, 1, 2), valu("v_add_nc_u32", 4, 3, 1)]);
    let second = program(&[valu("v_sub_nc_u32", 3, 1, 2), valu("v_or_b32", 5, 1, 2), valu("v_add_nc_u32", 4, 3, 1)]);
    let merged = pengvin_shader::merge::merge(&[&first, &second]).expect("merged");
    let runner = Runner::new(VkContext::global().expect("Vulkan")).expect("harness runner");

    // Act: the merged pipeline runs as each program in turn, then as the first again.
    let alone = [&first, &second].map(|code| {
        let pipeline = build(&runner, code, None);
        let lanes = run(&runner, pipeline, code, 0);
        runner.destroy(pipeline);
        lanes
    });
    let pipeline = build(&runner, &merged.code, Some(merged.variants.clone()));
    let as_each = [0, 1, 0].map(|v| run(&runner, pipeline, &merged.code, v));
    runner.destroy(pipeline);

    // Assert
    assert_ne!(alone[0], alone[1], "the two programs compute different registers");
    for (k, (got, v)) in as_each.iter().zip([0, 1, 0]).enumerate() {
        assert_eq!(got, &alone[v], "run {k} of the merged pipeline, as program {v}");
    }
}
