use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::process::{Command, Stdio};

use crate::harness::asm::{Arg, Mods, assemble, program};
use crate::harness::Mode;

use super::ops::*;
use super::{HostGfx, MeshTopology, ShaderOptions, ShaderStage, Target, translate_gfx10_to_spirv};

const S_ENDPGM: u32 = 0xBF81_0000;

pub(super) fn words_to_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

pub(super) fn validate_spirv(bytes: &[u8], target: &str) -> Result<(), String> {
    let mut child = Command::new("spirv-val")
        .args(["--target-env", target, "-"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spirv-val is required for shader validation");
    let write = child.stdin.take().unwrap().write_all(bytes);
    let out = child.wait_with_output().unwrap();
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    write.map_err(|err| err.to_string())
}

#[track_caller]
pub(super) fn assert_spirv_valid(bytes: &[u8]) {
    validate_spirv(bytes, "vulkan1.3").expect("spirv-val");
}

/// `assert_spirv_valid`, but an error line is tolerated when it names a VUID the
/// installed spirv-val reports wrongly.
#[track_caller]
pub(super) fn assert_spirv_valid_except(bytes: &[u8], allowed: &[&str]) {
    let Err(err) = validate_spirv(bytes, "vulkan1.3") else {
        return;
    };
    let bad: Vec<&str> = err
        .lines()
        .filter(|line| line.contains("error:"))
        .filter(|line| !allowed.iter().any(|vuid| line.contains(vuid)))
        .collect();
    assert!(bad.is_empty(), "spirv-val: {err}");
}

pub(super) fn instructions(words: &[u32]) -> impl Iterator<Item = &[u32]> {
    let mut rest = &words[5..];
    std::iter::from_fn(move || {
        let len = (*rest.first()? >> 16) as usize;
        assert!(len > 0 && len <= rest.len(), "malformed SPIR-V instruction");
        let (inst, tail) = rest.split_at(len);
        rest = tail;
        Some(inst)
    })
}

pub(super) fn spirv_ops(words: &[u32]) -> impl Iterator<Item = (u32, &[u32])> {
    instructions(words).map(|w| (w[0] & 0xffff, &w[1..]))
}

pub(super) fn spirv_insts(words: &[u32]) -> Vec<(u32, &[u32])> {
    spirv_ops(words).collect()
}

pub(super) fn count_op(words: &[u32], opcode: u32) -> usize {
    spirv_ops(words).filter(|&(op, _)| op == opcode).count()
}

fn named_id(words: &[u32], opcode: u32, name: &str) -> Option<u32> {
    spirv_ops(words).find_map(|(op, args)| {
        if op != opcode || args.len() < 2 {
            return None;
        }
        let bytes = args[1..].iter().flat_map(|w| w.to_le_bytes()).take_while(|&b| b != 0);
        bytes.eq(name.bytes()).then_some(args[0])
    })
}

fn find_ext_inst_word_counts(words: &[u32], ext_name: &str) -> Vec<(u32, usize)> {
    let Some(id) = named_id(words, OP_EXT_INST_IMPORT, ext_name) else { return Vec::new() };
    spirv_ops(words)
        .filter(|(op, args)| *op == OP_EXT_INST && args.len() >= 4 && args[2] == id)
        .map(|(_, args)| (args[3], args.len() + 1))
        .collect()
}

#[test]
fn translates_all_shader_stages_and_validates() {
    let code = words_to_bytes(&[S_ENDPGM]);
    for stage in [
        ShaderStage::Compute,
        ShaderStage::Vertex,
        ShaderStage::Pixel,
        ShaderStage::Mesh,
        ShaderStage::Amplification,
        ShaderStage::Geometry,
        ShaderStage::Hull,
        ShaderStage::Domain,
    ] {
        let opts = ShaderOptions {
            stage,
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert_eq!(compiled.words[0], SPIRV_MAGIC);
        assert_eq!(compiled.words[1], SPIRV_VERSION_1_6);
        assert_spirv_valid(&compiled.as_bytes());
    }
}

#[test]
fn compute_global_mem_and_lds_validates() {
    let words = [
        0xF404_0100, 0xFA00_0000, // s_load_dwordx2 s[4:5], s[0:1], 0
        0x7E02_0204, // v_mov_b32 v1, s4
        0x7E04_0205, // v_mov_b32 v2, s5
        0xDC30_8000, 0x037D_0001, // global_load_dword v3, v[1:2], off
        0xD834_0000, 0x0000_0300, // ds_write_b32 v0, v3
        0xBF8A_0000, // s_barrier
        0xD8D8_0000, 0x0400_0000, // ds_read_b32 v4, v0
        0xDC70_8000, 0x007D_0401, // global_store_dword v[1:2], v4, off
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        workgroup_size: [64, 1, 1],
        lds_bytes: 1024,
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert!(compiled.lds_dwords >= 256);
    assert_spirv_valid(&compiled.as_bytes());
}

#[test]
fn padded_compute_group_guards_vector_stores_with_exec() {
    let code = words_to_bytes(&[
        0x7E02_0280, // v_mov_b32 v1, 0
        0x7E04_0280, // v_mov_b32 v2, 0
        0x7E08_0281, // v_mov_b32 v4, 1
        0xDC70_8000, 0x007D_0401, // global_store_dword v[1:2], v4, off
        S_ENDPGM,
    ]);
    for (threads, needs_exec_guard) in [(20, true), (32, false)] {
        let options = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [threads, 1, 1],
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &options).unwrap();
        assert_eq!(compiled.workgroup_size, [32, 1, 1]);

        // The source has no branches. Any conditional branch in this fixture guards the store.
        let mut constant_true = None;
        let mut conditions = Vec::new();
        let mut words = &compiled.words[5..];
        while let Some(&word) = words.first() {
            let length = (word >> 16) as usize;
            assert!((1..=words.len()).contains(&length));
            match word & 0xFFFF {
                OP_CONSTANT_TRUE => constant_true = Some(words[2]),
                OP_BRANCH_CONDITIONAL => conditions.push(words[1]),
                _ => {}
            }
            words = &words[length..];
        }
        assert!(!conditions.is_empty());
        assert_eq!(
            conditions.iter().any(|&id| Some(id) != constant_true),
            needs_exec_guard,
            "wrong store guard for a {threads}-thread group"
        );
    }
}

#[test]
fn v_sharp_buffer_load_and_formatted_load_validates() {
    let words = [
        0xE030_1000, 0x8001_0100, // buffer_load_dword v1, v0, s[4:7], 0 offen
        0xE00C_2000, 0x8001_0400, // buffer_load_format_xyzw v[4:7], v0, s[4:7], 0 idxen
        0xE070_1000, 0x8001_0100, // buffer_store_dword v1, v0, s[4:7], 0 offen
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        full_buffers: true,
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
}

/// A typed access on the card reads the host's format from a table by the V#'s 7-bit FORMAT.
/// 78-127 name no buffer format on the console: they take the invalid entry, not
/// 32_32_32_32_FLOAT's (77).
#[test]
fn a_reserved_buffer_format_is_not_32_32_32_32_float_on_the_card() {
    let words = [
        0xE00C_2000, 0x8001_0400, // buffer_load_format_xyzw v[4:7], v0, s[4:7], 0 idxen
        0xE01C_2000, 0x8001_0400, // buffer_store_format_xyzw v[4:7], v0, s[4:7], 0 idxen
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let opts = ShaderOptions { stage: ShaderStage::Compute, target: Target { gfx: HostGfx::Gfx12, ..Target::default() }, ..ShaderOptions::default() };
    let shader = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert!(shader.uses_raw_desc, "the accesses are on the card");
    let mut constants = HashMap::new();
    let mut tables = Vec::new();
    for (op, args) in spirv_ops(&shader.words) {
        match op {
            OP_CONSTANT if args.len() == 3 => {
                constants.insert(args[1], args[2]);
            }
            OP_CONSTANT_COMPOSITE => tables.push(args[2..].iter().map(|id| constants.get(id).copied()).collect::<Vec<_>>()),
            _ => {}
        }
    }
    // Dynamic typed native accesses decode format metadata in scalar ALU rather than emitting a
    // 79-entry rodata LUT (whose 4-SGPR descriptor would stay live across the entire shader).
    assert!(
        tables.iter().all(|t| t.len() != 79),
        "dynamic typed native path must not emit a 79-entry rodata format LUT"
    );
    // Reserved format 0 and 78..=127 map to host 0 (`none`), while format 77 maps to host 63.
    assert_eq!(super::mem::gfx11_buffer_format(0), 0);
    assert_eq!(super::mem::gfx11_buffer_format(77), 63);
    for f in 78..128 {
        assert_eq!(super::mem::gfx11_buffer_format(f), 0);
    }
    let valid = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions { strip_custom_ext_for_validation: true, ..opts.clone() },
    )
    .unwrap();
    assert_spirv_valid(&valid.as_bytes());
}

/// On a GFX10.3 host, native buffer accesses carry RESOURCE_LEVEL (bit 24) in V# word 3, typed ones
/// with OOB_SELECT = 3 as on GFX11/GFX12, keep
/// every console 7-bit format 1..=77 natively (including GFX10-only formats that GFX12 drops),
/// map 0 and 78-127 to the empty 32_UINT entry, and fall back to software with `full_buffers`.
#[test]
fn gfx10_3_native_buffers_keep_console_formats_and_set_resource_level() {
    let words = [
        0xE030_1000, 0x8001_0100, // buffer_load_dword v1, v0, s[4:7], 0 offen
        0xE00C_2000, 0x8001_0400, // buffer_load_format_xyzw v[4:7], v0, s[4:7], 0 idxen
        0xE800_0000 | 75 << 19 | 3 << 16 | 1 << 13, 0x8001_0800, // tbuffer_load_format_xyzw v[8:11], v0, s[4:7], format 75, 0 idxen
        0xE070_1000, 0x8001_0100, // buffer_store_dword v1, v0, s[4:7], 0 offen
        0xF420_0302, 0xFA00_0000, // s_buffer_load_dword s12, s[4:7], 0
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        target: Target { gfx: HostGfx::Gfx10_3, ..Target::default() },
        ..ShaderOptions::default()
    };
    let shader = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert!(shader.uses_raw_desc, "GFX10.3 uses native buffer instructions");
    let calls = find_ext_inst_word_counts(&shader.words, RADV_RAW_DESC_EXT_NAME);
    assert_eq!(
        calls.iter().map(|&(op, _)| op).collect::<Vec<_>>(),
        vec![
            RADV_RAW_DESC_BUFFER_LOAD,
            RADV_RAW_DESC_BUFFER_LOAD,
            RADV_RAW_DESC_BUFFER_LOAD,
            RADV_RAW_DESC_BUFFER_STORE,
            RADV_RAW_DESC_BUFFER_LOAD,
        ]
    );
    let insts = spirv_insts(&shader.words);
    let constants: HashMap<u32, u32> = insts
        .iter()
        .filter(|(op, a)| *op == OP_CONSTANT && a.len() == 3)
        .map(|(_, a)| (a[1], a[2]))
        .collect();
    // Raw V# and typed V# both set RESOURCE_LEVEL (bit 24) on GFX10.3; typed ones are raw-bounds.
    let raw_w3 = 4 | 5 << 3 | 6 << 6 | 7 << 9 | 22 << 12 | 1 << 24;
    assert!(constants.values().any(|&v| v == raw_w3), "raw/scalar V# sets RESOURCE_LEVEL");
    assert!(constants.values().any(|&v| v == 0x3100_0000), "typed V# sets OOB_SELECT = 3 and RESOURCE_LEVEL");
    let tables: Vec<Vec<Option<u32>>> = insts
        .iter()
        .filter(|(op, _)| *op == OP_CONSTANT_COMPOSITE)
        .map(|(_, a)| a[2..].iter().map(|id| constants.get(id).copied()).collect())
        .collect();
    assert!(
        tables.iter().all(|t| t.len() != 79),
        "GFX10.3 dynamic typed native path must not emit a 79-entry rodata format LUT"
    );
    let valid = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions { strip_custom_ext_for_validation: true, ..opts.clone() },
    )
    .unwrap();
    assert_spirv_valid(&valid.as_bytes());
    // full_buffers disables the native path on GFX10.3 as on GFX12.
    let full = translate_gfx10_to_spirv(&code, &ShaderOptions { full_buffers: true, ..opts }).unwrap();
    assert!(!full.uses_raw_desc);
    assert_spirv_valid(&full.as_bytes());
}

const TYPED_LOAD_TAP: u64 = 0x7DAD_0000;

#[test]
fn a_dynamic_vsharp_format_is_lowered_as_the_tables_say_for_all_128_formats() {
    // buffer_load_format_xyzw v[4:7], off, s[4:7], 0
    let code = words_to_bytes(&[0xE00C_0000, 0x8001_0400, S_ENDPGM]);
    for gfx in [HostGfx::Gfx10_3, HostGfx::Gfx12] {
        let opts = ShaderOptions { stage: ShaderStage::Compute, user_sgpr_count: 16, target: Target { gfx, ..Target::default() }, ..ShaderOptions::default() };
        let words = translate_gfx10_to_spirv(&code, &opts).unwrap().words;
        let format_mask = if gfx == HostGfx::Gfx10_3 { 0x7F } else { 0x3F };
        let loaded = |fmt: u32, num_records: u32| {
            let mut sgprs = [0; 16];
            sgprs[4..8].copy_from_slice(&[0x1000, 0, num_records, 3 << 28 | fmt << 12 | 4 | 5 << 3 | 6 << 6 | 7 << 9]);
            let mut mem = HashMap::new();
            eval_spirv_lane0_traced_with_push(&words, &sgprs, &mut mem);
            let w3 = mem[&(TYPED_LOAD_TAP + 12)];
            (w3 >> 12 & format_mask, w3 & 0xFFF, mem[&(TYPED_LOAD_TAP + 16)] != 0x8000_0000)
        };
        for fmt in 0..128 {
            let entry = super::mem::gfx10_format_entry(fmt);
            let host = match gfx {
                HostGfx::Gfx10_3 if entry != 0 => fmt,
                HostGfx::Gfx10_3 => 0,
                _ => super::mem::gfx11_buffer_format(fmt),
            };
            if host == 0 {
                assert_eq!(loaded(fmt, u32::MAX), (20, 0, false), "{gfx:?} format {fmt}: no host format");
                continue;
            }
            let channels = entry >> 28 & 7;
            let bytes = (0..4).map(|c| entry >> (6 * c) & 0x3F).sum::<u32>() / 8;
            let selects = (0..4).fold(0, |s, c| s | if c < channels { 4 + c } else { u32::from(c == 3) } << (3 * c));
            assert_eq!(loaded(fmt, bytes), (host, selects, true), "{gfx:?} format {fmt}: an element of {bytes} bytes fits");
            assert_eq!(loaded(fmt, bytes - 1), (host, selects, false), "{gfx:?} format {fmt}: one byte short");
        }
    }
}

#[test]
fn formatted_mtbuf_guard_covers_the_whole_element() {
    check_formatted_mtbuf_guard(75);
}

fn check_formatted_mtbuf_guard(format: u32) {
    use std::collections::BTreeMap;

    // tbuffer_load/store_format_xyzw for four 32-bit channels. A
    // raw V# with num_records=12 and index/offset 0 makes each 16-byte element
    // straddle the range: an element-wide guard rejects it, while the old
    // one-byte guard accepts it.
    let words = [
        0xE800_0000 | (format << 19) | (3 << 16) | (1 << 13),
        0x8001_0400,
        0xE800_0000 | (format << 19) | (7 << 16) | (1 << 13),
        0x8001_0800,
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        full_buffers: true,
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();

    // The offset guard compares byte_off <= limit - element_bytes. Follow the
    // element size through the mode select and subtraction into that comparison.
    let mut constants = BTreeMap::new();
    let mut full_element_ids = Vec::new();
    let mut full_end_ids = Vec::new();
    let mut full_element_guard_checks = 0;
    for (op, args) in spirv_ops(&compiled.words) {
        match (op, args) {
            (OP_CONSTANT, [_, id, value]) => { constants.insert(*id, *value); }
            (OP_SELECT, [_, id, _, size, _]) if constants.get(size) == Some(&16) => full_element_ids.push(*id),
            (OP_I_SUB, [_, id, _, size]) if full_element_ids.contains(size) => full_end_ids.push(*id),
            (OP_U_LESS_THAN_EQUAL, [_, _, _, end]) if full_end_ids.contains(end) => full_element_guard_checks += 1,
            _ => {}
        }
    }
    assert_eq!(full_element_guard_checks, 2, "load and store guards must subtract the full 16-byte size from the limit");
}

#[test]
fn compute_implicit_lod_uses_the_enabled_derivative_group() {
    let code = words_to_bytes(&[0xF080_0F08, 0x0042_0004, S_ENDPGM]);
    for (size, groups, expected) in [
        ([32, 1, 1], [true, true], Some(EXEC_MODE_DERIVATIVE_GROUP_LINEAR_KHR)),
        ([8, 8, 1], [true, true], Some(EXEC_MODE_DERIVATIVE_GROUP_LINEAR_KHR)),
        ([8, 8, 1], [false, true], None),
        ([8, 8, 1], [true, false], Some(EXEC_MODE_DERIVATIVE_GROUP_LINEAR_KHR)),
        ([8, 8, 1], [false, false], None),
    ] {
        let shader = translate_gfx10_to_spirv(&code, &ShaderOptions {
            workgroup_size: size,
            target: Target { compute_derivative_groups: groups, ..Target::default() },
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        }).unwrap();
        let (mut i, mut modes) = (5, Vec::new());
        while i < shader.words.len() {
            let op = shader.words[i] & 0xffff;
            if op == OP_EXECUTION_MODE {
                let mode = shader.words[i + 2];
                if matches!(mode, EXEC_MODE_DERIVATIVE_GROUP_LINEAR_KHR | EXEC_MODE_DERIVATIVE_GROUP_QUADS_KHR) {
                    modes.push(mode);
                }
            }
            i += (shader.words[i] >> 16) as usize;
        }
        assert_eq!(modes, expected.into_iter().collect::<Vec<_>>(), "{size:?} {groups:?}");
        assert_spirv_valid(&shader.as_bytes());
    }
}

#[test]
fn radv_raw_desc_sample_and_uav_contract() {
    let words = [
        0xF080_0F08, 0x0042_0004, // image_sample v[0:3], v[4:5], s[8:15], s[16:19] dmask:0xf dim:2D
        0xF000_0F08, 0x0002_0804, // image_load v[8:11], v[4:5], s[8:15] dmask:0xf dim:2D
        0xF020_0F08, 0x0002_0004, // image_store v[0:3], v[4:5], s[8:15] dmask:0xf dim:2D
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let prod_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        ..ShaderOptions::default()
    };
    let prod = translate_gfx10_to_spirv(&code, &prod_opts).unwrap();
    assert!(prod.uses_raw_desc);
    let calls = find_ext_inst_word_counts(&prod.words, RADV_RAW_DESC_EXT_NAME);
    assert_eq!(
        calls,
        vec![
            (RADV_RAW_DESC_SAMPLE, 13),
            (RADV_RAW_DESC_UAV_LOAD, 9),
            (RADV_RAW_DESC_UAV_STORE, 10),
        ]
    );

    let val_opts = ShaderOptions {
        strip_custom_ext_for_validation: true,
        ..prod_opts
    };
    let val = translate_gfx10_to_spirv(&code, &val_opts).unwrap();
    assert_spirv_valid(&val.as_bytes());
}

#[test]
fn radv_bvh64_intersect_ray_contract() {
    // MIMG opcode 0xe7 ((w0 >> 18) & 0x7f = 0x67, w0 & 1 = 1), r128=1 (w0 bit 15)
    let words = [
        0xF19C_8F01, 0x0002_0004, // image_bvh64_intersect_ray v[0:3], v[4:15], s[8:11]
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let prod_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        ..ShaderOptions::default()
    };
    let prod = translate_gfx10_to_spirv(&code, &prod_opts).unwrap();
    assert!(prod.uses_bvh64);
    let calls = find_ext_inst_word_counts(&prod.words, RADV_BVH64_EXT_NAME);
    assert_eq!(calls, vec![(RADV_BVH64_INTERSECT_RAY, 11)]);

    let val_opts = ShaderOptions {
        strip_custom_ext_for_validation: true,
        ..prod_opts
    };
    let val = translate_gfx10_to_spirv(&code, &val_opts).unwrap();
    assert_spirv_valid(&val.as_bytes());
}

/// An a16 ray's direction and inverse direction are the six halves after its origin in order, two
/// to a dword: what reaches the intersection is `dir.x dir.y`, `dir.z inv.x`, `inv.y inv.z`.
#[test]
fn an_a16_ray_takes_its_halves_in_order() {
    // 1, 2, -0.5 and 4, 0.25, -8 as halves, after the node, tmax and origin.
    let dwords = [0x40, 0, 0x4000_0000, 0, 0, 0, 0x3C00 | 0x4000 << 16, 0xB800 | 0x4400 << 16, 0x3400 | 0xC800 << 16];
    let halves = [0x3C00, 0x4000, 0xB800, 0x4400, 0x3400, 0xC800];
    let mut insns: Vec<Vec<u32>> = dwords
        .iter()
        .enumerate()
        .map(|(k, &v)| assemble("v_mov_b32", Some(Arg::V(4 + k as u8)), &[Arg::Lit(v)], Mods::default()).unwrap())
        .collect();
    insns.push(vec![0xF19C_8F01, 0x4002_0004]);
    let code = program(&insns);
    let fields = crate::gfx10::decode(&code).unwrap().iter().find_map(|i| match i.fields(false) {
        crate::gfx10::Fields::Image { a16, addr, .. } => Some((a16, addr)),
        _ => None,
    });
    assert_eq!(fields, Some((true, vec![crate::gfx10::Operand::Vector { reg: 4, dwords: 9 }])));
    for ray_nodes in [super::RayNodes::Native, super::RayNodes::Lowered] {
        let options = ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target { ray_nodes, ..Target::default() },
            ..ShaderOptions::default()
        };
        let words = translate_gfx10_to_spirv(&code, &options).unwrap().words;
        let insts = spirv_insts(&words);
        let def = |id: u32| {
            insts
                .iter()
                .find(|(op, a)| !matches!(*op, OP_NAME | OP_MEMBER_NAME | OP_DECORATE | OP_MEMBER_DECORATE) && a.len() > 1 && a[1] == id)
                .copied()
        };
        let constant = |mut id: u32| loop {
            match def(id) {
                Some((OP_CONSTANT, a)) => return a[2],
                Some((OP_BITCAST | OP_COPY_OBJECT, a)) => id = a[2],
                other => panic!("{ray_nodes:?}: {id} is {other:?}, not a constant dword"),
            }
        };
        let mut got = Vec::new();
        for (op, a) in &insts {
            if *op != OP_COMPOSITE_CONSTRUCT || a.len() != 5 {
                continue;
            }
            let picks: Option<Vec<u32>> = a[2..]
                .iter()
                .map(|&c| match def(c) {
                    Some((OP_COMPOSITE_EXTRACT, e)) => match def(e[2]) {
                        Some((OP_EXT_INST, u)) if u[3] == GLSL_UNPACK_HALF_2X16 => {
                            Some(constant(u[4]) >> (16 * e[3]) & 0xFFFF)
                        }
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            if let Some(picks) = picks {
                got.extend(picks);
            }
        }
        assert_eq!(got, halves, "{ray_nodes:?}");
    }
}

#[test]
fn lowered_ray_nodes_intersect_in_spirv_and_validate() {
    for words in [[0xF19C_8F01, 0x0002_0004, S_ENDPGM], [0xF198_8F01, 0x0002_0004, S_ENDPGM]] {
        let code = words_to_bytes(&words);
        let options = ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target { ray_nodes: super::RayNodes::Lowered, ..Target::default() },
            ..ShaderOptions::default()
        };
        let lowered = translate_gfx10_to_spirv(&code, &options).unwrap();
        assert!(!lowered.uses_bvh64);
        assert!(find_ext_inst_word_counts(&lowered.words, RADV_BVH64_EXT_NAME).is_empty());
        assert_spirv_valid(&lowered.as_bytes());
    }
    let code = words_to_bytes(&[0xF19C_8F01, 0x0002_0004, 0xF19C_8F01, 0x0002_1004, S_ENDPGM]);
    let options = ShaderOptions {
        stage: ShaderStage::Compute,
        target: Target { ray_nodes: super::RayNodes::Lowered, ..Target::default() },
        ..ShaderOptions::default()
    };
    let twice = translate_gfx10_to_spirv(&code, &options).unwrap();
    let count = |op: u32| spirv_insts(&twice.words).iter().filter(|i| i.0 == op).count();
    assert_eq!((count(OP_FUNCTION), count(OP_FUNCTION_CALL)), (2, 2));
    assert_spirv_valid(&twice.as_bytes());
    // NVIDIA's seams together: the node words rebased into the arena.
    let target = Target {
        ray_nodes: super::RayNodes::Lowered,
        descriptors: super::Descriptors::Indexed,
        addresses: super::Addresses::Rebased,
        ..Target::default()
    };
    let nvidia = translate_gfx10_to_spirv(&code, &ShaderOptions { target, ..options.clone() }).unwrap();
    assert_spirv_valid(&nvidia.as_bytes());
}

#[test]
fn pixel_shader_interp_wqm_demote_and_compr_export_validates() {
    let words = [
        0xBEFE_0A7E, // s_wqm_b64 exec, exec
        0xC808_0000, // v_interp_p1_f32 v2, v0, attr0.x
        0xC809_0001, // v_interp_p2_f32 v2, v1, attr0.x
        0x7C22_0480, // v_cmpx_lt_f32 0, v2
        0xD52F_0004, 0x0002_0502, // v_cvt_pkrtz_f16_f32 v4, v2, v2
        0xF800_1C0F, 0x0000_0404, // exp mrt0 v4, v4, v4, v4 compr done vm
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let opts = ShaderOptions {
        stage: ShaderStage::Pixel,
        wave64: true,
        ps_input_addr: 0x2 | (0xF << 8),
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert!(compiled.uses_demote);
    assert_spirv_valid(&compiled.as_bytes());
}

#[test]
fn dual_source_blend_puts_the_second_export_at_location_0_index_1() {
    let code = words_to_bytes(&[
        0xf800_000f, 0x0302_0302, // exp mrt0 v2, v3, v2, v3
        0xf800_181f, 0x0504_0504, // exp mrt1 v4, v5, v4, v5 done vm
        S_ENDPGM,
    ]);
    let decorations = |dual: bool| {
        let opts = ShaderOptions {
            stage: ShaderStage::Pixel,
            ps_dual_source: dual,
            ps_col_format: 0x44,
            ps_shader_mask: if dual { 0xf0 } else { 0xff },
            ..ShaderOptions::default()
        };
        let out = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert_spirv_valid(&out.as_bytes());
        let insts = spirv_insts(&out.words);
        let of = |dec: u32| -> BTreeSet<(u32, u32)> {
            insts.iter().filter(|&&(op, a)| op == OP_DECORATE && a[1] == dec).map(|&(_, a)| (a[0], a[2])).collect()
        };
        let locations = of(DEC_LOCATION);
        let indices: HashMap<_, _> = of(DEC_INDEX).into_iter().collect();
        if dual {
            let stores: Vec<_> = insts.iter().filter_map(|&(op, a)| {
                (op == OP_STORE).then(|| indices.get(&a[0]).copied()).flatten()
            }).collect();
            assert_eq!(stores, [0, 1]);
        }
        (locations, indices)
    };

    let (locations, indices) = decorations(true);
    assert_eq!(locations.len(), 2);
    assert!(locations.iter().all(|&(_, loc)| loc == 0));
    assert_eq!(indices.len(), 2);

    let (locations, indices) = decorations(false);
    let mut plain: Vec<u32> = locations.iter().map(|&(_, loc)| loc).collect();
    plain.sort_unstable();
    assert_eq!(plain, vec![0, 1], "without dual-source blending each export keeps its own location");
    assert!(indices.is_empty());
}

#[test]
fn per_vertex_interpolation_uses_one_barycentric_builtin_per_family() {
    let code = words_to_bytes(&[
        0xc810_0000, 0xc811_0001, // attr0.x with the first interpolation set
        0xc814_0102, 0xc815_0103, // attr0.y with the second interpolation set
        0xf800_180f, 0x0504_0504, S_ENDPGM,
    ]);
    for (input, builtin, interpolation) in [
        (0x06, BUILTIN_BARY_COORD_KHR, GLSL_INTERPOLATE_AT_CENTROID),
        (0x60, BUILTIN_BARY_COORD_NO_PERSP_KHR, GLSL_INTERPOLATE_AT_CENTROID),
        (0x03, BUILTIN_BARY_COORD_KHR, GLSL_INTERPOLATE_AT_SAMPLE),
        (0x30, BUILTIN_BARY_COORD_NO_PERSP_KHR, GLSL_INTERPOLATE_AT_SAMPLE),
    ] {
        let output = translate_gfx10_to_spirv(&code, &ShaderOptions {
            stage: ShaderStage::Pixel,
            wave64: false,
            ps_input_addr: input,
            ..ShaderOptions::default()
        }).unwrap();
        assert_spirv_valid(&output.as_bytes());
        assert_eq!(
            spirv_insts(&output.words).iter()
                .filter(|&&(op, a)| op == OP_DECORATE && a[1] == DEC_BUILTIN && a[2] == builtin)
                .count(),
            1,
        );
        assert!(find_ext_inst_word_counts(&output.words, "GLSL.std.450")
            .iter().any(|&(op, _)| op == interpolation));
    }
}

#[test]
fn half_pixel_interp_uses_packed_vertices_only_when_p2_rounds_locally() {
    use crate::native::PS_INPUT_FP16;
    let code = |first: u32, second: u32| words_to_bytes(&[
        0xbfa4_0000 | first,
        0xd742_0002, 0x0202_0000, // v_interp_p1ll_f16 v2, v0, attr0.x
        0xd75a_0002, 0x040a_0200, // v_interp_p2_f16 v2, v1, attr0.x, v2
        0xbfa4_0000 | second,
        0xd742_0003, 0x0202_0040, // v_interp_p1ll_f16 v3, v0, attr0.y
        0xd75a_0003, 0x040e_0240, // v_interp_p2_f16 v3, v1, attr0.y, v3
        0xf800_180f, 0x0302_0302, // exp mrt0 v2, v3, v2, v3 done vm
        S_ENDPGM,
    ]);
    for (first, second, native_rtz, barycentric, per_vertex, execution_rtz) in [
        (0, 0, false, true, false, false),
        (12, 12, true, true, false, true),
        (12, 12, false, true, true, false),
        (0, 12, true, true, true, false),
        (0, 12, true, false, false, false),
    ] {
        let opts = ShaderOptions {
            stage: ShaderStage::Pixel,
            wave64: false,
            ps_input_addr: 1 << 5, // linear center
            ps_input_cntl: vec![PS_INPUT_FP16],
            target: Target {
                rounds_halves_toward_zero: native_rtz,
                fragment_barycentric: barycentric,
                ..Target::default()
            },
            ..ShaderOptions::default()
        };
        let code = code(first, second);
        let out = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert_eq!(super::rect_interpolates_all(&code, &opts), !per_vertex);
        assert_spirv_valid(&out.as_bytes());
        let insts = spirv_insts(&out.words);
        assert_eq!(insts.iter().any(|&(op, a)| op == OP_DECORATE && a[1] == DEC_PER_VERTEX_KHR), per_vertex);
        assert_eq!(insts.iter().any(|&(op, a)| op == OP_CAPABILITY && a[0] == CAP_STORAGE_INPUT_OUTPUT_16), !per_vertex);
        assert_eq!(insts.iter().any(|&(op, a)| op == OP_EXECUTION_MODE && a[1] == EXEC_MODE_ROUNDING_MODE_RTZ), execution_rtz);
    }
}

#[test]
fn a_flat_read_among_interpolated_halves_needs_a_rectangle_copy() {
    let code = words_to_bytes(&[
        0xd742_0002, 0x0202_0000, 0xd75a_0002, 0x040a_0200, // attr0.x, linear center
        0xc80e_0102, // v_interp_mov_f32 v3, p0, attr0.y
        0xf800_180f, 0x0302_0302, S_ENDPGM,
    ]);
    let opts = ShaderOptions {
        stage: ShaderStage::Pixel,
        ps_input_addr: 1 << 5,
        ps_input_cntl: vec![crate::native::PS_INPUT_FP16],
        ..ShaderOptions::default()
    };
    let out = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_eq!(super::rect_gs::pixel_reads(&out.words).unwrap().copy, [0]);
    assert!(!super::rect_interpolates_all(&code, &opts));
}

#[test]
fn split_qualifiers_keep_only_the_local_rounding_attribute_per_vertex() {
    use crate::native::PS_INPUT_FP16;
    let code = words_to_bytes(&[
        // attr0.x: linear center, nearest.
        0xd742_0004, 0x0202_0000, 0xd75a_0004, 0x0412_0200,
        0xbfa4_000c,
        // attr0.y: linear centroid, locally toward zero.
        0xd742_0005, 0x0202_0440, 0xd75a_0005, 0x0416_0640,
        0xbfa4_0000,
        // attr1: same two interpolation sets, but both are nearest.
        0xd742_0006, 0x0202_0001, 0xd75a_0006, 0x041a_0201,
        0xd742_0007, 0x0202_0441, 0xd75a_0007, 0x041e_0641,
        0xf800_180f, 0x0706_0504, S_ENDPGM,
    ]);
    let mut opts = ShaderOptions {
        stage: ShaderStage::Pixel,
        wave64: false,
        ps_input_addr: (1 << 5) | (1 << 6),
        ps_input_cntl: vec![PS_INPUT_FP16, PS_INPUT_FP16 | 1],
        ..ShaderOptions::default()
    };
    opts.ps_input_splits = super::pixel_splits(&code, &opts.ps_input_cntl, opts.ps_in_control, &opts);
    assert_eq!(opts.ps_input_splits, vec![(1, 6)]);
    let out = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&out.as_bytes());
    let insts = spirv_insts(&out.words);
    let per_vertex: Vec<_> = insts.iter().filter(|&&(op, a)| op == OP_DECORATE && a[1] == DEC_PER_VERTEX_KHR).map(|&(_op, a)| a[0]).collect();
    assert_eq!(per_vertex.len(), 1);
    assert!(insts.iter().any(|&(op, a)| op == OP_DECORATE && a == [per_vertex[0], DEC_LOCATION, 0]));
    assert!(insts.iter().any(|&(op, a)| op == OP_DECORATE && a[1] == DEC_LOCATION && a[2] == 6));

    opts.target.fragment_barycentric = false;
    assert_eq!(super::pixel_splits(&code, &opts.ps_input_cntl, opts.ps_in_control, &opts), vec![(0, 6), (1, 6)]);

    // Two sets in the same family can also use a sample and center. There's still one
    // BaryCoordNoPerspKHR input and the sample location is evaluated explicitly.
    opts.target.fragment_barycentric = true;
    opts.ps_input_addr = (1 << 4) | (1 << 5);
    opts.ps_input_splits = super::pixel_splits(&code, &opts.ps_input_cntl, opts.ps_in_control, &opts);
    assert_eq!(opts.ps_input_splits, vec![(1, 5)]);
    let out = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&out.as_bytes());
    assert!(find_ext_inst_word_counts(&out.words, "GLSL.std.450").iter().any(|&(op, _)| op == GLSL_INTERPOLATE_AT_SAMPLE));
}

#[test]
fn mesh_shader_alloc_and_exports_validates() {
    let words = [
        0xBEFC_03FF, 0x0000_1003, // s_mov_b32 m0, 0x1003
        0xBF90_0009, // s_sendmsg 9 (GS_ALLOC_REQ)
        0xF800_08CF, 0x0302_0100, // exp pos0 v0, v1, v2, v3 done
        0xF800_0141, 0x0000_0004, // exp prim v4, off, off, off
        0xF800_020F, 0x0302_0100, // exp param0 v0, v1, v2, v3
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let opts = ShaderOptions {
        stage: ShaderStage::Mesh,
        wave64: true,
        workgroup_size: [64, 1, 1],
        mesh_max_vertices: 64,
        mesh_max_primitives: 64,
        mesh_topology: MeshTopology::Triangles,
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
}

#[test]
fn region_keeps_scalar_vccz_read_after_vector_compare() {
    // The compare makes VCC nonzero on a wave with active lanes. The scalar read must
    // see that result and give the vector store zero, even if VCC was zero on entry.
    let words = [
        0x7D84_0100, // v_cmp_eq_u32 vcc_lo, v0, v0
        0xBE87_03FB, // s_mov_b32 s7, vccz
        0x7E08_0207, // v_mov_b32 v4, s7
        0xDC70_8000, 0x007D_0401, // global_store_dword v[1:2], v4, off
        S_ENDPGM,
    ];
    let insts = crate::gfx10::decode(&words_to_bytes(&words)).unwrap();
    let plan = super::execflow::plan_region(&insts, 0, false, false, false, false, false).unwrap();
    assert_eq!(plan.end, 1, "VCCZ must wait for the vector compare");
    assert!(plan.hoisted.is_empty());

    let mut control = words;
    control[1] = 0xBE87_0380; // s_mov_b32 s7, 0: independent of VCC
    let insts = crate::gfx10::decode(&words_to_bytes(&control)).unwrap();
    let plan = super::execflow::plan_region(&insts, 0, false, false, false, false, false).unwrap();
    assert_eq!(plan.hoisted, [1]);
}

const SAMPLE_TAP: u64 = 0xDE5C_0000;

/// The T# and S# the module's `RADV.raw_desc` sample receives, run with `sgprs` as its user SGPRs.
fn sampled_descriptors(words: &[u32], sgprs: &[u32; 16]) -> ([u32; 8], [u32; 4]) {
    let mut mem = HashMap::new();
    eval_spirv_lane0_traced_with_push(words, sgprs, &mut mem);
    let tapped = |k: u64| mem[&(SAMPLE_TAP + 4 * k)];
    (std::array::from_fn(|k| tapped(k as u64)), std::array::from_fn(|k| tapped(8 + k as u64)))
}

#[test]
fn raw_desc_t_sharp_is_moved_back_to_the_host_s_bits_only_on_gfx12() {
    let words = [
        0xBE90_03FF, 0x0000_0123, // s_mov_b32 s16, 0x123
        0xBE91_03FF, 0x0123_4567, // s_mov_b32 s17, 0x01234567
        0xBE92_03FF, 0x2000_0001, // s_mov_b32 s18, 0x20000001
        0xBE93_03FF, 0xC000_0005, // s_mov_b32 s19, 0xc0000005
        0xF080_0F08, 0x0082_0004, // image_sample v[0:3], v[4:5], s[8:15], s[16:19]
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let t_sharp = [0x1111_1111, 0x3E00_2222, 0x3333_3333, 0x0005_A444, 0x5555_5555, 0x6666_6666, 0x7777_7777, 0x8888_8888];
    let mut sgprs = [0; 16];
    sgprs[8..].copy_from_slice(&t_sharp);
    let sampled = |host_gfx| {
        let opts = ShaderOptions { stage: ShaderStage::Compute, user_sgpr_count: 16, target: Target { gfx: host_gfx, ..Target::default() }, ..ShaderOptions::default() };
        sampled_descriptors(&translate_gfx10_to_spirv(&code, &opts).unwrap().words, &sgprs)
    };
    let (old_t, old_s) = sampled(HostGfx::Gfx10_3);
    let (new_t, new_s) = sampled(HostGfx::Gfx12);
    assert_eq!(old_t, t_sharp);
    assert_eq!(old_s, [0x123, 0x0123_4567, 0x2000_0001, 0xC000_0005], "the S# is what the program stored in s[16:19]");
    assert_eq!(sampled(HostGfx::Gfx11).0, old_t, "GFX11 keeps the console's mip range bits: its T# goes as it is");
    assert_ne!(new_t, old_t, "GFX12's T# comes back from the console's mip range bits (#419)");
    // Control, the S# is converted for GFX12: the comparison sees a conversion.
    assert_ne!(new_s, old_s, "a literal S# is converted per generation");
}

#[test]
fn no_lds_multiwave_buffer_exchange_gets_buffer_barrier_semantics() {
    let store = [0xE070_2000, 0x8001_0201]; // buffer_store_dword v2, v1, s[4:7], 0 idxen
    let load = [0xE030_2000, 0x8001_0000]; // buffer_load_dword v0, v0, s[4:7], 0 idxen
    let lds = [0xD834_0000, 0x0000_0203]; // ds_write_b32 v3, v2
    let barrier = [0xBF8A_0000];
    let base = MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY;
    let options = ShaderOptions { stage: ShaderStage::Compute, wave64: true, workgroup_size: [128, 1, 1], lds_bytes: 128, full_buffers: true, ..ShaderOptions::default() };
    for (parts, wave64, size, expected) in [
        (vec![&store[..], &barrier, &load], true, 128, base | MEM_SEM_UNIFORM_MEMORY),
        (vec![&store[..], &barrier, &load], false, 64, base | MEM_SEM_UNIFORM_MEMORY),
        (vec![&store[..], &barrier, &load], true, 64, base),
        // wave-fminmax default ON: LDS no longer drops barrier memory semantics
        // (`PENGVIN_WAVE_FMINMAX=0` restores the legacy drop).
        (vec![&store[..], &lds, &barrier, &load], true, 128, base | MEM_SEM_UNIFORM_MEMORY),
        (vec![&store[..], &barrier], true, 128, base),
        (vec![&barrier[..], &load], true, 128, base),
    ] {
        let code = parts.into_iter().flatten().copied().chain([S_ENDPGM]).collect::<Vec<_>>();
        let opts = ShaderOptions { wave64, workgroup_size: [size, 1, 1], ..options.clone() };
        let shader = translate_gfx10_to_spirv(&words_to_bytes(&code), &opts).unwrap();
        let insts = spirv_insts(&shader.words);
        let barriers: Vec<_> = insts.iter().filter(|(opcode, _)| *opcode == OP_CONTROL_BARRIER).collect();
        assert_eq!(barriers.len(), 1);
        let operand = barriers[0].1[2];
        let semantics = insts.iter().find(|(opcode, args)| *opcode == OP_CONSTANT && args[1] == operand).unwrap().1[2];
        assert_eq!(semantics, expected);
        let volatile_load = insts.iter().any(|(opcode, args)| *opcode == OP_LOAD && args.get(3).is_some_and(|mask| mask & MEM_ACCESS_VOLATILE != 0));
        assert_eq!(volatile_load, expected != base);
        assert_spirv_valid(&shader.as_bytes());
    }
}

#[test]
fn image_barrier_does_not_enable_unrelated_buffer_memory_access() {
    let image_store = [0xF020_1F08, 0x0003_000A];
    let image_load = [0xF000_1108, 0x0003_0200];
    let buffer_store = [0xE070_2000, 0x8001_0201];
    let buffer_load = [0xE030_2000, 0x8001_0000];
    let barrier = [0xBF8A_0000];
    let base = MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY;
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        workgroup_size: [128, 1, 1],
        strip_custom_ext_for_validation: true,
        ..ShaderOptions::default()
    };
    for (parts, extras) in [
        (vec![&image_store[..], &barrier, &image_load, &buffer_load], MEM_SEM_IMAGE_MEMORY),
        (vec![&image_store[..], &barrier, &buffer_load], 0),
        (vec![&image_store[..], &buffer_store, &barrier, &image_load, &buffer_load], MEM_SEM_IMAGE_MEMORY | MEM_SEM_UNIFORM_MEMORY),
    ] {
        let code = parts.into_iter().flatten().copied().chain([S_ENDPGM]).collect::<Vec<_>>();
        let shader = translate_gfx10_to_spirv(&words_to_bytes(&code), &opts).unwrap();
        let insts = spirv_insts(&shader.words);
        let operand = insts.iter().find(|(opcode, _)| *opcode == OP_CONTROL_BARRIER).unwrap().1[2];
        let semantics = insts.iter().find(|(opcode, args)| *opcode == OP_CONSTANT && args[1] == operand).unwrap().1[2];
        assert_eq!(semantics, base | extras);
        let volatile_load = insts.iter().any(|(opcode, args)| *opcode == OP_LOAD && args.get(3).is_some_and(|mask| mask & MEM_ACCESS_VOLATILE != 0));
        assert_eq!(volatile_load, extras & MEM_SEM_UNIFORM_MEMORY != 0);
        assert_spirv_valid(&shader.as_bytes());
    }
}

#[test]
fn native_buffer_scalar_and_image_coherence_flags() {
    use std::collections::HashMap;
    let raw_desc_calls = |words: &[u32]| -> Vec<(u32, u32)> {
        let insts = spirv_insts(words);
        let ext_id = insts
            .iter()
            .find(|(op, args)| {
                *op == OP_EXT_INST_IMPORT
                    && args[1..]
                        .iter()
                        .flat_map(|w| w.to_le_bytes())
                        .take_while(|&b| b != 0)
                        .collect::<Vec<_>>()
                        == RADV_RAW_DESC_EXT_NAME.as_bytes()
            })
            .expect("RADV.raw_desc import")
            .1[0];
        let consts: HashMap<u32, u32> = insts
            .iter()
            .filter(|(op, args)| *op == OP_CONSTANT && args.len() == 3)
            .map(|(_, args)| (args[1], args[2]))
            .collect();
        insts
            .iter()
            .filter(|(op, args)| *op == OP_EXT_INST && args[2] == ext_id)
            .map(|(_, args)| (args[3], consts[&args[4]]))
            .collect()
    };

    let buf_store = |glc: bool| [0xE070_2000 | (u32::from(glc) << 14), 0x8001_0201]; // buffer_store_dword
    let buf_load = |glc: bool| [0xE030_2000 | (u32::from(glc) << 14), 0x8001_0000]; // buffer_load_dword
    let fmt_store = |glc: bool| [0xE010_2000 | (u32::from(glc) << 14), 0x8001_0201]; // buffer_store_format_x
    let fmt_load = |glc: bool| [0xE000_2000 | (u32::from(glc) << 14), 0x8001_0000]; // buffer_load_format_x
    let sbuf_load = |glc: bool| [0xF420_0200 | (u32::from(glc) << 16), 0x0800_0000]; // s_buffer_load_dword
    let img_store = |glc: bool| [0xF020_1108 | (u32::from(glc) << 13), 0x0003_000A]; // image_store 2d
    let img_load = |glc: bool| [0xF000_1108 | (u32::from(glc) << 13), 0x0003_0200]; // image_load 2d
    let img_store_mip = |glc: bool| [0xF024_1108 | (u32::from(glc) << 13), 0x0003_000A]; // image_store_mip 2d
    let img_load_mip = |glc: bool| [0xF004_1108 | (u32::from(glc) << 13), 0x0003_0200]; // image_load_mip 2d
    let img_atomic_add_rtn = [0xF048_1108 | (1 << 13), 0x0003_0200]; // image_atomic_add 2d glc (return-prev)
    let lds = [0xD834_0000, 0x0000_0203]; // ds_write_b32
    let barrier = [0xBF8A_0000];

    let gfx12 = |size: u32| ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [size, 1, 1],
        target: Target { gfx: HostGfx::Gfx12, ..Target::default() },
        ..ShaderOptions::default()
    };
    let compile = |parts: &[&[u32]], size: u32| {
        let code: Vec<u32> = parts.iter().flat_map(|p| p.iter().copied()).chain([S_ENDPGM]).collect();
        let shader = translate_gfx10_to_spirv(&words_to_bytes(&code), &gfx12(size)).unwrap();
        raw_desc_calls(&shader.words)
    };
    let is_coherent = |(_, flags): &(u32, u32)| flags & RAW_DESC_FLAG_COHERENT != 0;

    // 1. No-LDS multi-wave barrier: buffer raw, formatted, and scalar loads/stores all get COHERENT.
    let calls = compile(&[&buf_store(false), &fmt_store(false), &barrier, &buf_load(false), &fmt_load(false), &sbuf_load(false)], 128);
    assert_eq!(calls.len(), 5);
    assert!(calls.iter().all(is_coherent), "expected all native buffer ops coherent: {calls:x?}");

    // 2. Single-wave compute without glc: none of the plain buffer ops get COHERENT.
    let calls = compile(&[&buf_store(false)[..], &fmt_store(false), &barrier, &buf_load(false), &fmt_load(false), &sbuf_load(false)], 32);
    assert!(calls.iter().all(|c| !is_coherent(c)), "unexpected COHERENT: {calls:x?}");
    // 2b. LDS multi-wave (wave-fminmax default on): barrier semantics retained, buffer ops coherent.
    let calls = compile(&[&buf_store(false)[..], &lds, &barrier, &buf_load(false), &sbuf_load(false)], 128);
    assert!(calls.iter().all(is_coherent), "expected all coherent with LDS+wave_fminmax: {calls:x?}");

    // 3. Explicit glc on single-wave shader propagates COHERENT to raw, formatted, scalar, and image ops
    //    (including image_load_mip switching to UAV_LOAD), but NOT image_atomic return-previous glc.
    let calls = compile(
        &[&buf_store(true), &buf_load(true), &fmt_store(true), &fmt_load(true), &sbuf_load(true),
          &img_store(true), &img_load(true), &img_store_mip(true), &img_load_mip(true), &img_atomic_add_rtn],
        32,
    );
    let ops: Vec<(u32, bool)> = calls.iter().map(|&(op, fl)| (op, fl & RAW_DESC_FLAG_COHERENT != 0)).collect();
    assert_eq!(
        ops,
        vec![
            (RADV_RAW_DESC_BUFFER_STORE, true),
            (RADV_RAW_DESC_BUFFER_LOAD, true),
            (RADV_RAW_DESC_BUFFER_STORE, true),
            (RADV_RAW_DESC_BUFFER_LOAD, true),
            (RADV_RAW_DESC_BUFFER_LOAD, true),
            (RADV_RAW_DESC_UAV_STORE, true),
            (RADV_RAW_DESC_UAV_LOAD, true),
            (RADV_RAW_DESC_UAV_STORE, true),
            (RADV_RAW_DESC_UAV_LOAD, true),
            (RADV_RAW_DESC_UAV_ATOMIC, false),
        ]
    );

    // 4. Plain single-wave image_load_mip keeps RADV_RAW_DESC_FETCH without COHERENT.
    let calls = compile(&[&img_load_mip(false)], 32);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, RADV_RAW_DESC_FETCH);
    assert!(!is_coherent(&calls[0]));

    // 5. No-LDS multi-wave image barrier makes image_load/store/mip coherent (and image_load_mip
    //    uses UAV_LOAD), without forcing unrelated buffer loads coherent.
    let calls = compile(&[&img_store(false), &img_store_mip(false), &barrier, &img_load(false), &img_load_mip(false), &buf_load(false), &sbuf_load(false)], 128);
    let ops: Vec<(u32, bool)> = calls.iter().map(|&(op, fl)| (op, fl & RAW_DESC_FLAG_COHERENT != 0)).collect();
    assert_eq!(
        ops,
        vec![
            (RADV_RAW_DESC_UAV_STORE, true),
            (RADV_RAW_DESC_UAV_STORE, true),
            (RADV_RAW_DESC_UAV_LOAD, true),
            (RADV_RAW_DESC_UAV_LOAD, true),
            (RADV_RAW_DESC_BUFFER_LOAD, false),
            (RADV_RAW_DESC_BUFFER_LOAD, false),
        ]
    );

    // 6. Buffer-only barrier does not force unrelated image loads coherent.
    let calls = compile(&[&buf_store(false), &barrier, &buf_load(false), &img_load(false), &img_load_mip(false)], 128);
    let ops: Vec<(u32, bool)> = calls.iter().map(|&(op, fl)| (op, fl & RAW_DESC_FLAG_COHERENT != 0)).collect();
    assert_eq!(
        ops,
        vec![
            (RADV_RAW_DESC_BUFFER_STORE, true),
            (RADV_RAW_DESC_BUFFER_LOAD, true),
            (RADV_RAW_DESC_UAV_LOAD, false),
            (RADV_RAW_DESC_FETCH, false),
        ]
    );
}

fn translate_valu_gfx10_3(name: &str, mods: Mods) -> Vec<u32> {
    let inst = assemble(name, Some(Arg::V(0)), &[Arg::V(1), Arg::V(2), Arg::V(3)], mods).unwrap();
    let code = program(&[inst]);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        vgprs: 16,
        workgroup_size: [64, 1, 1],
        target: Target { gfx: HostGfx::Gfx10_3, ..Target::default() },
        harness: Some(Mode { trace: false, block: None, loads: None }),
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    compiled.words
}

fn glsl_ops(words: &[u32]) -> Vec<u32> {
    find_ext_inst_word_counts(words, "GLSL.std.450")
        .into_iter()
        .map(|(op, _)| op)
        .collect()
}

fn half_conversions(words: &[u32]) -> (Vec<bool>, bool) {
    let insts = spirv_insts(words);
    let precise: BTreeSet<u32> = insts.iter().filter(|&&(op, args)| op == OP_DECORATE && args[1] == DEC_NO_CONTRACTION).map(|&(_, args)| args[0]).collect();
    let half = insts.iter().find(|&&(op, args)| op == OP_TYPE_FLOAT && args[1] == 16).map(|&(_, args)| args[0]);
    let converts = insts.iter().filter(|&&(op, args)| op == OP_F_CONVERT && Some(args[0]) == half).map(|&(_, args)| precise.contains(&args[1])).collect();
    let fmas = insts.iter().filter(|&&(op, args)| op == OP_EXT_INST && args[3] == GLSL_FMA).all(|&(_, args)| precise.contains(&args[1]));
    (converts, fmas)
}

#[test]
fn a_mixed_halfs_conversion_takes_no_f32_fma() {
    // The console rounds once: no f32 FMA before the conversion and no float step, so nothing may be contracted or folded.
    for name in ["v_fma_mixlo_f16", "v_fma_mixhi_f16"] {
        let words = translate_valu_gfx10_3(name, Mods::default());
        assert_eq!(half_conversions(&words).0, vec![true], "{name}");
        assert!(!glsl_ops(&words).contains(&GLSL_FMA), "{name}");
        let insts = spirv_insts(&words);
        let precise: BTreeSet<u32> = insts.iter().filter(|&&(op, args)| op == OP_DECORATE && args[1] == DEC_NO_CONTRACTION).map(|&(_, args)| args[0]).collect();
        assert!(!insts.iter().any(|&(op, _)| [OP_F_ADD, OP_F_SUB, OP_F_MUL].contains(&op)), "{name}");
        let converts: Vec<u32> = insts.iter().filter(|&&(op, _)| op == OP_F_CONVERT).map(|&(_, args)| args[1]).collect();
        assert!(converts.iter().all(|id| precise.contains(id)), "{name}");
        let doubles: Vec<u32> = insts.iter().filter(|&&(op, a)| op == OP_TYPE_FLOAT && a[1] == 64).map(|&(_, a)| a[0]).collect();
        assert!(!insts.iter().any(|&(op, a)| op != OP_TYPE_FLOAT && a.len() >= 2 && doubles.contains(&a[0])), "{name}: no double");
    }
    // Two instructions round twice: both stay precise.
    let two = program(&[
        assemble("v_fma_f32", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2), Arg::V(3)], Mods::default()).unwrap(),
        assemble("v_cvt_f16_f32", Some(Arg::V(0)), &[Arg::V(4)], Mods::default()).unwrap(),
    ]);
    let options = ShaderOptions { stage: ShaderStage::Compute, wave64: true, vgprs: 16, workgroup_size: [64, 1, 1], target: Target { gfx: HostGfx::Gfx10_3, ..Target::default() }, harness: Some(Mode { trace: false, block: None, loads: None }), ..ShaderOptions::default() };
    let compiled = translate_gfx10_to_spirv(&two, &options).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    assert_eq!(half_conversions(&compiled.words), (vec![true], true));
}

/// The first two tables are rows the RTX 4060 Ti got wrong, and one more tie behind a denormal.
/// Each row also runs with the rounding written at run time from a register, which the
/// translation picks from a variable.
#[test]
fn a_mixed_fma_to_a_half_rounds_the_exact_value_once() {
    use crate::harness::instructions::{Reference, Runs, Start};
    use Arg::{Lit, V};
    const OUT: u64 = 0x2000_0000;
    const OLD: u32 = 0x5555_aaaa;
    // RADV without the mixed FMA, which rounds halves toward zero by the program's mode; NVIDIA,
    // where the translation rounds them toward zero itself; and a host without the mode whose
    // `PackHalf2x16` rounds toward zero.
    let hosts = [
        ("stock RADV", Target::default()),
        ("NVIDIA", Target { pack_half_not_rtz: true, rounds_halves_toward_zero: false, ..Target::default() }),
        ("no mode", Target { rounds_halves_toward_zero: false, ..Target::default() }),
    ];
    // A shader's shape, not its literals, decides whether it is valid.
    let mut validated = BTreeSet::new();
    let mut check = |rows: &[([u32; 3], bool, bool, u16)]| -> Vec<String> {
        let mut wrong = Vec::new();
        for (&(ops, toward_zero, clamp, half), at_run_time) in rows.iter().flat_map(|row| [(row, false), (row, true)]) {
            let float_mode = if toward_zero && !at_run_time { 0xCC } else { 0xC0 };
            // s_setreg_b32 hwreg(HW_REG_MODE, 2, 2), s4
            let mode = [assemble("s_mov_b32", Some(Arg::S(4)), &[Lit(if toward_zero { 3 } else { 0 })], Mods::default()).unwrap(), vec![assemble_setreg_from(4)]];
            for name in ["v_fma_mixlo_f16", "v_fma_mixhi_f16"] {
                let mut body = if at_run_time { mode.to_vec() } else { Vec::new() };
                body.extend([
                    assemble("v_mov_b32", Some(V(1)), &[Lit(ops[0])], Mods::default()).unwrap(),
                    assemble("v_mov_b32", Some(V(2)), &[Lit(ops[1])], Mods::default()).unwrap(),
                    assemble("v_mov_b32", Some(V(3)), &[Lit(ops[2])], Mods::default()).unwrap(),
                    assemble("v_mov_b32", Some(V(4)), &[Lit(OLD)], Mods::default()).unwrap(),
                    assemble(name, Some(V(4)), &[V(1), V(2), V(3)], Mods { clamp, ..Mods::default() }).unwrap(),
                ]);
                let want = if name == "v_fma_mixhi_f16" { OLD & 0xffff | u32::from(half) << 16 } else { OLD & 0xffff_0000 | u32::from(half) };
                let reference = Reference.run(&program(&body), &Start { float_mode, ..Start::default() }).unwrap().v[4][0];
                assert_eq!(reference, want, "the interpreter's {name} of {ops:08x?}, toward zero {toward_zero}, clamp {clamp}, at run time {at_run_time}");
                body.push(assemble("v_mov_b32", Some(V(5)), &[Lit(OUT as u32)], Mods::default()).unwrap());
                body.push(assemble("v_mov_b32", Some(V(6)), &[Lit((OUT >> 32) as u32)], Mods::default()).unwrap());
                body.push(vec![0xDC70_8000, 0x007D_0405]); // global_store_dword v[5:6], v4, off
                for (host, target) in &hosts {
                    let opts = ShaderOptions { stage: ShaderStage::Compute, wave64: true, workgroup_size: [64, 1, 1], float_mode, target: *target, ..ShaderOptions::default() };
                    let compiled = translate_gfx10_to_spirv(&program(&body), &opts).unwrap();
                    if validated.insert((*host, name, at_run_time, toward_zero, clamp)) {
                        assert_spirv_valid(&compiled.as_bytes());
                    }
                    let mut mem = HashMap::from([(OUT, 0xdead_beef)]);
                    let undefined = eval_spirv_lane0_traced(&compiled.words, &mut mem);
                    let got = mem[&OUT];
                    if got != want || !undefined.is_empty() {
                        let undefined = if undefined.is_empty() { "" } else { " (undefined)" };
                        wrong.push(format!("{host} {name} {ops:08x?} toward zero {toward_zero} clamp {clamp} at run time {at_run_time}: {got:#010x}{undefined}, interpreter {want:#010x}"));
                    }
                }
            }
        }
        wrong
    };
    // The f32 FMA drops 2^-48, and the conversion sees a tie. The third is past the tie only by
    // what the f64 sum drops. The last is one only once the denormal is flushed, which the host's
    // own `v_fma_mix*` would do and doubles need not.
    let ties = [
        ([0x3380_0000, 0x3380_0000, 0x3f80_1000], false, false, 0x3c01),
        ([0x3380_0000, 0xb380_0000, 0xbf80_1000], false, false, 0xbc01),
        ([0x3f80_1000, 0x3f80_0000, 0x1780_0000], false, false, 0x3c01),
        ([0x3f80_1000, 0x3f80_0000, 0x0000_0001], false, false, 0x3c00),
    ];
    assert_eq!(check(&ties), Vec::<String>::new());
    // The f32 FMA gives 65520 exactly, which is a tie to infinity, or overflows before the
    // conversion toward zero.
    let overflows = [
        ([0xbf80_0000, 0x477f_f000, 0x00ff_ffff], false, false, 0xfbff),
        ([0xd015_02f9, 0x00ff_ffff, 0x477f_f000], false, false, 0x7bff),
        ([0x8080_0000, 0x4380_0000, 0x477f_f000], false, false, 0x7bff),
        ([0x3380_0000, 0xc000_0000, 0x477f_f000], false, false, 0x7bff),
        ([0x7f7f_ffff, 0xbfc0_0000, 0x0040_0000], true, false, 0xfbff),
        ([0xff7f_ffff, 0x4b80_0001, 0xbf00_0000], true, false, 0xfbff),
    ];
    assert_eq!(check(&overflows), Vec::<String>::new());
    // Infinities, a product past f32's range, an exact sum, 1 - 2^-60 (in doubles, to nearest
    // the sum rounds away from the exact value, toward zero it does not), a zero, and clamped results.
    let edges = [
        ([0x3f80_0000, 0x3f80_0000, 0xa180_0000], false, false, 0x3c00),
        ([0x3f80_0000, 0x3f80_0000, 0xa180_0000], true, false, 0x3bff),
        ([0x7f80_0000, 0x3f80_0000, 0x0000_0000], false, false, 0x7c00),
        ([0xff80_0000, 0x3f80_0000, 0x0000_0000], true, false, 0xfc00),
        ([0x7f7f_ffff, 0x7f7f_ffff, 0x0000_0000], false, false, 0x7c00),
        ([0x7f7f_ffff, 0xff7f_ffff, 0x0000_0000], true, false, 0xfbff),
        ([0x3fc0_0000, 0x4000_0000, 0x3e80_0000], false, false, 0x4280),
        ([0x3f80_0000, 0xbf80_0000, 0x3f80_0000], true, false, 0x0000),
        ([0x3f80_0000, 0x3f80_0000, 0x3f80_0000], false, true, 0x3c00),
        ([0xbf80_0000, 0x3f80_0000, 0x0000_0000], false, true, 0x0000),
        ([0x3380_0000, 0x3380_0000, 0x3f00_1000], false, true, 0x3801),
    ];
    assert_eq!(check(&edges), Vec::<String>::new());
}

#[test]
fn v_med3_f32_handles_nan_via_min3_fallback() {
    let words = translate_valu_gfx10_3("v_med3_f32", Mods::default());
    let insts = spirv_insts(&words);
    let nans = insts.iter().filter(|&&(op, _)| op == OP_IS_NAN).count();
    let glsl = glsl_ops(&words);
    let nmin = glsl.iter().filter(|&&op| op == GLSL_N_MIN).count();
    let nmax = glsl.iter().filter(|&&op| op == GLSL_N_MAX).count();
    let preserves_f32 = insts.iter().any(|&(op, args)| {
        op == OP_EXECUTION_MODE
            && args.len() >= 3
            && args[1] == EXEC_MODE_SIGNED_ZERO_INF_NAN_PRESERVE
            && args[2] == 32
    });
    assert!(preserves_f32, "expected SignedZeroInfNanPreserve for f32");
    assert_eq!(nans, 3, "v_med3_f32 must test all three operands for NaN");
    assert_eq!(nmin, 3, "v_med3_f32 must emit NMin for lo, t, and the NaN fallback least");
    assert_eq!(nmax, 2, "v_med3_f32 must emit NMax for hi and middle");
}

#[test]
fn v_cvt_pk_u8_f32_clamps_with_nmin_nmax_and_rounds_ties_to_even() {
    let words = translate_valu_gfx10_3("v_cvt_pk_u8_f32", Mods::default());
    let insts = spirv_insts(&words);
    let glsl = glsl_ops(&words);
    assert!(glsl.contains(&GLSL_N_MAX), "v_cvt_pk_u8_f32 must lower-clamp with NMax so NaN maps to 0");
    assert!(glsl.contains(&GLSL_N_MIN), "v_cvt_pk_u8_f32 must upper-clamp with NMin");
    assert!(!glsl.contains(&GLSL_F_CLAMP), "v_cvt_pk_u8_f32 must not use FClamp (NaN undefined)");
    assert!(glsl.contains(&GLSL_ROUND_EVEN), "v_cvt_pk_u8_f32 must round ties-to-even before ConvertFToU");
    assert!(insts.iter().any(|&(op, _)| op == OP_CONVERT_F_TO_U));
    assert!(insts.iter().any(|&(op, _)| op == OP_BITFIELD_INSERT));
}

#[test]
fn v_cubesc_and_v_cubetc_flip_sign_bitwise_to_preserve_subnormals() {
    for name in ["v_cubesc_f32", "v_cubetc_f32"] {
        for mods in [Mods::default(), Mods { abs: 0b010, neg: 0b101, ..Mods::default() }] {
            let words = translate_valu_gfx10_3(name, mods);
            let insts = spirv_insts(&words);
            let has_fneg = insts.iter().any(|&(op, _)| op == OP_F_NEGATE);
            let has_xor = insts.iter().any(|&(op, _)| op == OP_BITWISE_XOR);
            assert!(!has_fneg, "{name} must not emit OpFNegate (ACO lowers it to v_mul_f32 -1.0, flushing subnormals)");
            assert!(has_xor, "{name} must flip sign bits with OpBitwiseXor");
        }
    }
}

#[test]
fn v_cubema_f32_preserves_major_sign_and_normalizes_zero() {
    let words = translate_valu_gfx10_3("v_cubema_f32", Mods::default());
    let insts = spirv_insts(&words);

    let mut defs: HashMap<u32, (u32, &[u32])> = HashMap::new();
    let mut glsl_id = None;
    for &(op, args) in &insts {
        if op == OP_EXT_INST_IMPORT && args.len() >= 2 {
            let mut bytes = Vec::new();
            for &w in &args[1..] {
                for b in w.to_le_bytes() {
                    if b == 0 {
                        break;
                    }
                    bytes.push(b);
                }
            }
            if bytes == b"GLSL.std.450" {
                glsl_id = Some(args[0]);
            }
        }
        if matches!(op, OP_EXT_INST | OP_SELECT | OP_F_MUL | OP_BITCAST | OP_F_ORD_EQUAL) && args.len() >= 2 {
            defs.insert(args[1], (op, args));
        }
    }
    let glsl_id = glsl_id.expect("GLSL.std.450 import");

    let fmul_args = insts
        .iter()
        .find_map(|&(op, args)| (op == OP_F_MUL).then_some(args))
        .expect("v_cubema_f32 must emit OpFMul by 2.0");
    let ma_id = fmul_args[2];
    let (ma_op, ma_args) = defs[&ma_id];
    assert_eq!(ma_op, OP_SELECT, "major axis must come from OpSelect");

    // Selected branches must not come from GLSL FAbs (which would strip the sign bit).
    let is_fabs = |id: u32| -> bool {
        matches!(defs.get(&id), Some(&(OP_EXT_INST, a)) if a.len() >= 4 && a[2] == glsl_id && a[3] == GLSL_F_ABS)
    };
    let z_branch = ma_args[3];
    let xy_branch = ma_args[4];
    assert!(!is_fabs(z_branch), "v_cubema_f32 must select signed z, not |z|");
    let (xy_op, xy_args) = defs[&xy_branch];
    assert_eq!(xy_op, OP_SELECT);
    assert!(!is_fabs(xy_args[3]), "v_cubema_f32 must select signed y, not |y|");
    assert!(!is_fabs(xy_args[4]), "v_cubema_f32 must select signed x, not |x|");

    assert!(
        insts.iter().any(|&(op, args)| op == OP_F_ORD_EQUAL && args.len() >= 4 && args[2] == ma_id),
        "v_cubema_f32 must check ma == 0.0 so -0.0 normalizes to +0.0"
    );
}

#[test]
fn half_packs_can_correct_a_driver_that_does_not_round_toward_zero() {
    const OUT: u32 = 0x2000_0000;
    // Just below 1.0: toward zero it is the half 0x3bff, to nearest 0x3c00.
    let program_of = |body: &[u32]| {
        let mut words = vec![0x7E04_02FF, 0x3F7F_FFFF]; // v_mov_b32 v2, 0x3f7fffff
        words.extend([0x7E00_02FF, OUT, 0x7E02_0280]); // v_mov_b32 v0, OUT; v_mov_b32 v1, 0
        words.extend_from_slice(body);
        words.extend([0xDC70_8000, 0x007D_0400, S_ENDPGM]); // global_store_dword v[0:1], v4, off
        words_to_bytes(&words)
    };
    let pkrtz = program_of(&[0xD52F_0004, 0x0002_0502]); // v_cvt_pkrtz_f16_f32 v4, v2, v2
    // One conversion to nearest and one toward zero: the program is not run in one mode by the
    // host, so the second packs.
    let under_mode = program_of(&[
        0x7E08_0280, // v_mov_b32 v4, 0
        0x7E08_1502, // v_cvt_f16_f32 v4, v2
        0xBFA4_000C, // s_round_mode 12: halves and doubles toward zero
        0x7E08_1502, // v_cvt_f16_f32 v4, v2
    ]);
    for (name, code, want) in [("v_cvt_pkrtz_f16_f32", pkrtz, 0x3BFF_3BFF), ("toward zero by mode", under_mode, 0x3BFF)] {
        let packs = |pack_half_not_rtz| {
            let options = ShaderOptions { stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1], target: Target { pack_half_not_rtz, ..Target::default() }, ..ShaderOptions::default() };
            let compiled = translate_gfx10_to_spirv(&code, &options).unwrap();
            assert_spirv_valid(&compiled.as_bytes());
            let host_packs = spirv_ops(&compiled.words).filter(|&(op, a)| op == OP_EXT_INST && a.get(3) == Some(&GLSL_PACK_HALF_2X16)).count();
            let mut mem = HashMap::new();
            eval_spirv_lane0(&compiled.words, &mut mem);
            (host_packs > 0, mem[&u64::from(OUT)])
        };
        assert_eq!(packs(false), (true, want), "{name}: the host's pack rounds toward zero");
        assert_eq!(packs(true), (false, want), "{name}: the translation rounds toward zero without the host's pack");
    }
}

/// An f32 and its half toward zero, at the edges of each kind of half.
const HALVES_TOWARD_ZERO: &[(u32, u32)] = &[
    (0x477f_e000, 0x7bff), // 65504, the largest half
    (0x477f_efff, 0x7bff),
    (0x477f_f000, 0x7bff), // 65520, which rounds to infinity to nearest
    (0x4780_0000, 0x7bff),
    (0x7f7f_ffff, 0x7bff),
    (0xc77f_f000, 0xfbff),
    (0x7f80_0000, 0x7c00),
    (0xff80_0000, 0xfc00),
    (0x3f7f_ffff, 0x3bff), // just below 1.0, which it rounds to to nearest
    (0x3f80_0000, 0x3c00),
    (0x3f80_0001, 0x3c00),
    (0xbf7f_ffff, 0xbbff),
    (0x4049_0fdb, 0x4248),
    (0x387f_ffff, 0x03ff), // just below the smallest normal half
    (0x3880_0000, 0x0400), // the smallest normal half
    (0xb87f_ffff, 0x83ff),
    (0x3380_0000, 0x0001), // the smallest half
    (0x337f_ffff, 0x0000),
    (0x33c0_0000, 0x0001),
    (0xb380_0000, 0x8001),
    (0x0000_0001, 0x0000), // f32 denormals
    (0x807f_ffff, 0x8000),
    (0x0000_0000, 0x0000),
    (0x8000_0000, 0x8000),
    (0x7fc0_0000, 0x7e00), // NaNs keep their sign and the top of their payload
    (0xffc0_0000, 0xfe00),
    (0x7f80_0001, 0x7e00),
    (0x7fa0_0000, 0x7f00),
    (0xffff_ffff, 0xffff),
];

/// What one conversion program, translated for a host whose `PackHalf2x16` does not round toward
/// zero, stores for `inputs` in v2 and v3, with neither `PackHalf2x16` nor `UnpackHalf2x16` in it:
/// NVIDIA folds the pair, so the result may not depend on either.
fn stored_toward_zero(convert: &[Vec<u32>], inputs: [u32; 2], float_mode: u8) -> u32 {
    const OUT: u64 = 0x2000_0000;
    let mut words = vec![
        assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(inputs[0])], Mods::default()).unwrap(),
        assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit(inputs[1])], Mods::default()).unwrap(),
        assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0)], Mods::default()).unwrap(),
    ];
    words.extend_from_slice(convert);
    words.push(assemble("v_mov_b32", Some(Arg::V(0)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap());
    words.push(assemble("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit(0)], Mods::default()).unwrap());
    words.push(vec![0xDC70_8000, 0x007D_0400]); // global_store_dword v[0:1], v4, off
    let target = Target { pack_half_not_rtz: true, rounds_halves_toward_zero: false, ..Target::default() };
    let options = ShaderOptions { stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1], float_mode, target, ..ShaderOptions::default() };
    let compiled = translate_gfx10_to_spirv(&program(&words), &options).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let halves = spirv_ops(&compiled.words).filter(|&(op, a)| op == OP_EXT_INST && matches!(a.get(3), Some(&GLSL_PACK_HALF_2X16 | &GLSL_UNPACK_HALF_2X16))).count();
    assert_eq!(halves, 0, "the conversion packs or unpacks halves");
    let mut mem = HashMap::from([(OUT, 0xdead_beef)]);
    eval_spirv_lane0(&compiled.words, &mut mem);
    mem[&OUT]
}

#[test]
fn halves_toward_zero_are_worked_out_on_the_f32_bits() {
    use crate::harness::instructions::{Model, rows};
    let Some(Model::V2(model)) = rows().into_iter().find(|r| r.name == "v_cvt_pkrtz_f16_f32").map(|r| r.model) else {
        panic!("v_cvt_pkrtz_f16_f32 has a two-operand model");
    };
    let pkrtz = [assemble("v_cvt_pkrtz_f16_f32", Some(Arg::V(4)), &[Arg::V(2), Arg::V(3)], Mods::default()).unwrap()];
    // 0xCC: halves toward zero from the header, which this host cannot be asked for.
    let convert = [assemble("v_cvt_f16_f32", Some(Arg::V(4)), &[Arg::V(2)], Mods::default()).unwrap()];
    let n = HALVES_TOWARD_ZERO.len();
    let mut wrong = Vec::new();
    for (k, &(x, low)) in HALVES_TOWARD_ZERO.iter().enumerate() {
        let (y, high) = HALVES_TOWARD_ZERO[(k + 7) % n];
        let want = low | high << 16;
        assert_eq!(model(x, y), want, "the table leaves the model at ({x:#010x}, {y:#010x})");
        let packed = stored_toward_zero(&pkrtz, [x, y], 0xC0);
        if packed != want {
            wrong.push(format!("v_cvt_pkrtz_f16_f32 ({x:#010x}, {y:#010x}) gives {packed:#010x}, wants {want:#010x}"));
        }
        let narrowed = stored_toward_zero(&convert, [x, 0], 0xCC);
        if narrowed != low {
            wrong.push(format!("v_cvt_f16_f32 toward zero ({x:#010x}) gives {narrowed:#010x}, wants {low:#06x}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_program_starts_in_its_headers_half_rounding() {
    let store = [0xDC70_8000, 0x007D_0400, S_ENDPGM]; // global_store_dword v[0:1], v4, off
    let convert = [&[0x7E08_1502][..], &store].concat(); // v_cvt_f16_f32 v4, v2
    let add = [&assemble("v_add_f16", Some(Arg::V(4)), &[Arg::V(2), Arg::V(3)], Mods::default()).unwrap()[..], &store].concat();
    let from_integer = [&assemble("v_cvt_f16_u16", Some(Arg::V(4)), &[Arg::V(2)], Mods::default()).unwrap()[..], &store].concat();
    let on = |code: &[u32], float_mode: u8, host_rounds_halves_toward_zero: bool| {
        let options = ShaderOptions { stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1], float_mode, target: Target { rounds_halves_toward_zero: host_rounds_halves_toward_zero, ..Target::default() }, ..ShaderOptions::default() };
        let compiled = translate_gfx10_to_spirv(&words_to_bytes(code), &options).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        let insts = spirv_insts(&compiled.words);
        let toward_zero: Vec<u32> = insts.iter().filter(|&&(op, a)| op == OP_EXECUTION_MODE && a[1] == EXEC_MODE_ROUNDING_MODE_RTZ).map(|&(_, a)| a[2]).collect();
        assert_eq!(!toward_zero.is_empty(), insts.iter().any(|&(op, a)| op == OP_CAPABILITY && a[0] == CAP_ROUNDING_MODE_RTZ));
        let constant = |id: u32| insts.iter().find(|&&(op, a)| op == OP_CONSTANT && a[1] == id).map(|&(_, a)| a[2]);
        let packs = insts.iter().any(|&(op, a)| op == OP_EXT_INST && a.get(3) == Some(&GLSL_PACK_HALF_2X16));
        let modes: Vec<u32> = insts
            .iter()
            .filter(|&&(op, a)| op == OP_I_EQUAL && constant(a[3]) == Some(3))
            .filter_map(|&(_, a)| insts.iter().find(|&&(op, l)| op == OP_LOAD && l[1] == a[2]).map(|&(_, l)| l[2]))
            .filter_map(|var| insts.iter().find(|&&(op, v)| op == OP_VARIABLE && v[1] == var && v.len() == 4).and_then(|&(_, v)| constant(v[3])))
            .collect();
        (toward_zero, packs, modes)
    };
    let start = |code: &[u32], float_mode: u8| on(code, float_mode, true);
    // A host that cannot round halves toward zero for a program is asked for no mode: the
    // conversion packs toward zero itself, the field being known there from the header's start.
    assert_eq!(on(&convert, 0xCC, false), (vec![], true, vec![]));
    assert_eq!(on(&convert, 0xC0, false), (vec![], false, vec![]));
    for code in [&convert, &add, &from_integer] {
        assert_eq!(start(code, 0xC0), (vec![], false, vec![]));
        // 0xCC, as 2,356 of the title's programs carry: the host rounds halves, and doubles with
        // them, toward zero from the first instruction to the last, arithmetic included.
        assert_eq!(start(code, 0xCC), (vec![16, 64], false, vec![]));
    }
    let then_nearest = [&[0xBFA4_0000][..], &convert].concat(); // s_round_mode 0
    let then_zero = [&[0xBA80_0881, 3][..], &add].concat(); // s_setreg_imm32_b32 hwreg(HW_REG_MODE, 2, 2), 3
    for float_mode in [0xC0, 0xCC] {
        assert_eq!(start(&then_nearest, float_mode), (vec![], false, vec![]));
        assert_eq!(start(&then_zero, float_mode), (vec![16, 64], false, vec![]));
    }
    let both = [&[0x7E08_1502, 0xBFA4_000C][..], &convert].concat(); // v_cvt_f16_f32, s_round_mode 12, v_cvt_f16_f32
    assert_eq!(start(&both, 0xC0), (vec![], true, vec![]));
    let both = [&[0x7E08_1502, 0xBFA4_0000][..], &convert].concat();
    assert_eq!(start(&both, 0xCC), (vec![], true, vec![]));
    let mix = |name| assemble(name, Some(Arg::V(4)), &[Arg::V(1), Arg::V(2), Arg::V(3)], Mods::default()).unwrap();
    let fma = assemble("v_fma_f16", Some(Arg::V(4)), &[Arg::V(1), Arg::V(2), Arg::V(3)], Mods::default()).unwrap();
    for under in [&add[..add.len() - store.len()], &from_integer[..from_integer.len() - store.len()], &mix("v_fma_mixlo_f16"), &mix("v_fma_mixhi_f16"), &fma] {
        let both = [&[0xBA80_0881, 3][..], under, &[0xBA80_0881, 0], &convert].concat();
        assert_eq!(start(&both, 0xC0).0, vec![]);
        assert_eq!(start(&both, 0xC0).2, vec![]);
    }
    let unknown = [&[assemble_setreg_from(4)][..], &convert].concat();
    assert_eq!(start(&unknown, 0xC0), (vec![], true, vec![0]));
    assert_eq!(start(&unknown, 0xCC), (vec![], true, vec![3]));
}

#[test]
fn the_half_rounding_field_is_followed_through_constant_writes() {
    use super::{HalfRounding, half_rounding, rounds_by_mode};
    for name in ["v_add_f16", "v_mul_f16", "v_fma_f16", "v_cvt_f16_u16", "v_cvt_f16_i16", "v_cvt_f16_f32", "v_fma_mixlo_f16", "v_pk_fma_f16", "v_rcp_f16", "v_add_f64", "v_cvt_f64_i32", "v_interp_p2_f16", "v_ldexp_f16"] {
        assert!(rounds_by_mode(name), "{name}");
    }
    for name in ["v_interp_p1ll_f16", "v_pack_b32_f16", "v_add_f32", "v_cvt_u16_f16", "v_cvt_f32_f16", "v_cvt_pkrtz_f16_f32", "v_cmp_lt_f16", "v_min_f16", "v_pk_max_f16", "v_med3_f16", "v_floor_f16", "v_trunc_f64", "v_frexp_mant_f16", "v_cvt_i32_f64", "v_add_u16"] {
        assert!(!rounds_by_mode(name), "{name}");
    }
    let add = assemble("v_add_f16", Some(Arg::V(4)), &[Arg::V(2), Arg::V(3)], Mods::default()).unwrap();
    let of = |before: &[u32], float_mode: u8| {
        let code = [before, &add[..], &[S_ENDPGM]].concat();
        half_rounding(&words_to_bytes(&code), true, float_mode).unwrap()
    };
    let left = |at: usize| HalfRounding::Kept { left: vec![(at, "v_add_f16")] };
    assert_eq!(of(&[], 0xC0), HalfRounding::Nearest);
    assert_eq!(of(&[], 0xCC), HalfRounding::TowardZero);
    // hwreg(HW_REG_MODE, 2, 2): both bits of the field.
    assert_eq!(of(&[0xBA80_0881, 3], 0xC0), HalfRounding::TowardZero);
    assert_eq!(of(&[0xBA80_0881, 0], 0xCC), HalfRounding::Nearest);
    // hwreg(HW_REG_MODE, 0, 4): the single rounding with it, the field in bits 2-3 of the value.
    assert_eq!(of(&[0xBA80_1801, 0xC], 0xC0), HalfRounding::TowardZero);
    // hwreg(HW_REG_MODE, 3, 1): one bit of the two, the other kept. 0 then 2: not a mode the
    // translation runs the program in.
    assert_eq!(of(&[0xBA80_00C1, 1], 0xC0), left(8));
    // hwreg(HW_REG_MODE, 4, 4): the denormal modes, not the field.
    assert_eq!(of(&[0xBA80_1901, 0], 0xCC), HalfRounding::TowardZero);
    // Another hardware register.
    assert_eq!(of(&[0xBA80_0882, 3], 0xC0), HalfRounding::Nearest);
    // The field written, then written back before the half result.
    assert_eq!(of(&[0xBFA4_000C, 0xBFA4_0000], 0xC0), HalfRounding::Nearest);
    // s_setreg_b32 hwreg(HW_REG_MODE, 2, 2), s4: a value the code does not show.
    let from_register = assemble_setreg_from(4);
    assert_eq!(crate::gfx10::decode(&words_to_bytes(&[from_register, S_ENDPGM])).unwrap()[0].name(), Some("s_setreg_b32"));
    assert_eq!(of(&[from_register], 0xCC), HalfRounding::Kept { left: vec![] });
    let rsq = assemble("v_rsq_f16", Some(Arg::V(4)), &[Arg::V(2)], Mods::default()).unwrap();
    let code = [&[0xBA80_0881, 3][..], &rsq, &[0xBA80_0881, 0], &add, &[S_ENDPGM]].concat();
    assert_eq!(half_rounding(&words_to_bytes(&code), true, 0xC0).unwrap(), HalfRounding::Kept { left: vec![(8, "v_rsq_f16")] });
}

/// `s_setreg_b32 hwreg(HW_REG_MODE, 2, 2), s<reg>`.
fn assemble_setreg_from(reg: u32) -> u32 {
    0xB980_0881 | reg << 16
}

#[test]
fn half_rounding_changes_stay_between_vector_conversions() {
    for (writer, words) in [
        ("s_round_mode", &[0xBFA4_000C][..]),
        ("s_setreg_imm32_b32", &[0xBA80_0881, 3][..]), // MODE bits 2..3
        ("s_mov_b32", &[0xBE87_0380][..]), // independent scalar move
    ] {
        let code = [&[0x7E08_1500][..], words, &[0x7E0A_1500, S_ENDPGM]].concat();
        let insts = crate::gfx10::decode(&words_to_bytes(&code)).unwrap();
        assert_eq!(insts[0].name(), Some("v_cvt_f16_f32"));
        assert_eq!(insts[1].name(), Some(writer));
        assert_eq!(insts[2].name(), Some("v_cvt_f16_f32"));
        let plan = super::execflow::plan_region(&insts, 0, false, false, false, false, false).unwrap();
        if writer == "s_mov_b32" {
            assert_eq!(plan.hoisted, [1]);
        } else {
            assert_eq!(plan.end, 1, "{writer} must follow the first conversion");
            assert!(plan.hoisted.is_empty());
        }
    }
}

#[test]
fn integer_buffer_atomics_take_the_cards_own_instruction_on_gfx12() {
    // buffer_atomic_OP v1, v0, s[4:7], 0 offen glc (cmpswap: v[1:2])
    let atomic = |op: u32| words_to_bytes(&[0xE000_5000 | op << 18, 0x8001_0100, S_ENDPGM]);
    let native = |code: &[u8], host_gfx| {
        let opts = ShaderOptions { stage: ShaderStage::Compute, target: Target { gfx: host_gfx, ..Target::default() }, ..ShaderOptions::default() };
        let shader = translate_gfx10_to_spirv(code, &opts).unwrap();
        let calls = find_ext_inst_word_counts(&shader.words, RADV_RAW_DESC_EXT_NAME);
        (calls, shader.uses_raw_desc, spirv_insts(&shader.words).iter().any(|(op, _)| (OP_ATOMIC_EXCHANGE..=OP_ATOMIC_XOR).contains(op)))
    };
    for host in [HostGfx::Gfx10_3, HostGfx::Gfx12] {
        for op in [0x32, 0x36, 0x3b] {
            assert_eq!(native(&atomic(op), host), (vec![(RADV_RAW_DESC_BUFFER_ATOMIC, 12)], true, false), "{host:?} opcode {op:#x}");
        }
        assert_eq!(native(&atomic(0x31), host), (vec![(RADV_RAW_DESC_BUFFER_ATOMIC, 13)], true, false), "{host:?} cmpswap");
    }
    assert_eq!(native(&atomic(0x32), HostGfx::Gfx11), (vec![], false, true));
    for op in [0x34, 0x3c, 0x52] {
        let (calls, raw, spirv_atomic) = native(&atomic(op), HostGfx::Gfx12);
        assert!(calls.is_empty() && !raw, "opcode {op:#x} stays on the translation's atomic: {calls:?}");
        assert!(spirv_atomic || op == 0x34, "opcode {op:#x}");
    }
}

fn has_u64_constant(words: &[u32], value: u64) -> bool {
    spirv_insts(words)
        .iter()
        .any(|(op, a)| *op == OP_CONSTANT && a.len() == 4 && u64::from(a[2]) | u64::from(a[3]) << 32 == value)
}

#[test]
fn inline_const_248_uses_isa_bit_pattern_for_64bit_and_32bit() {
    use crate::harness::instructions::{Reference, Runs, Start};

    const EXPECTED_F64_BITS: u64 = 0x3fc4_5f30_6dc9_c882;
    const WRONG_F64_BITS: u64 = 0x3fc4_5f30_6dc9_c883;
    const EXPECTED_F32_BITS: u32 = 0x3e22_f983;

    let mov64 = assemble("s_mov_b64", Some(Arg::S(0)), &[Arg::Code(248)], Mods::default()).unwrap();
    let mov32 = assemble("v_mov_b32", Some(Arg::V(0)), &[Arg::Code(248)], Mods::default()).unwrap();
    let code = program(&[mov64, mov32]);

    let end = Reference.run(&code, &Start::default()).unwrap();
    let got_f64 = u64::from(end.s[0][0]) | (u64::from(end.s[0][1]) << 32);
    assert_eq!(got_f64, EXPECTED_F64_BITS, "exec 64-bit inline const 248");
    assert_eq!(end.v[0][0], EXPECTED_F32_BITS, "exec 32-bit inline const 248");

    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());

    let mut const_u64 = Vec::new();
    let mut const_u32 = Vec::new();
    let mut i = 5usize;
    while i < compiled.words.len() {
        let wc = (compiled.words[i] >> 16) as usize;
        let op = compiled.words[i] & 0xFFFF;
        if op == OP_CONSTANT {
            if wc == 5 {
                let bits = u64::from(compiled.words[i + 3]) | (u64::from(compiled.words[i + 4]) << 32);
                const_u64.push(bits);
            } else if wc == 4 {
                const_u32.push(compiled.words[i + 3]);
            }
        }
        i += wc;
    }

    assert!(
        const_u64.contains(&EXPECTED_F64_BITS),
        "SPIR-V missing 64-bit inline const 248 {EXPECTED_F64_BITS:#018x}; saw {const_u64:#x?}"
    );
    assert!(
        !const_u64.contains(&WRONG_F64_BITS),
        "SPIR-V emitted wrong 64-bit inline const 248 {WRONG_F64_BITS:#018x}"
    );
    assert!(
        const_u32.contains(&EXPECTED_F32_BITS),
        "SPIR-V missing 32-bit inline const 248 {EXPECTED_F32_BITS:#010x}"
    );
}

#[test]
fn packed_image_lod_queries_unpack_each_coordinate_pair() {
    let op_count = |dim: u32, a16: bool, is_lod: bool| {
        let query = if is_lod { 0xf180_0100 } else { 0xf038_0100 };
        let code = words_to_bytes(&[
            query | dim << 3,
            (u32::from(a16) << 30) | 0x0000_0102,
            0xf800_180f, 0x0101_0101, S_ENDPGM,
        ]);
        let options = ShaderOptions { stage: ShaderStage::Pixel, ..ShaderOptions::default() };
        let module = translate_gfx10_to_spirv(&code, &options).unwrap();
        spirv_insts(&module.words).iter()
            .filter(|&&(op, operands)| op == OP_EXT_INST && operands[3] == GLSL_UNPACK_HALF_2X16)
            .count()
    };
    assert_eq!(op_count(1, false, true), 0); // Two separate float coordinates.
    assert_eq!(op_count(1, true, true), 1); // 2D packed into one word.
    assert_eq!(op_count(3, true, true), 2); // Cube address spans two words.
    assert_eq!(op_count(1, true, false), 0); // RESINFO takes an integer mip level.
}

#[test]
fn the_harness_rounds_a_half_interpolation_as_the_reference_does() {
    // RADV's PackHalf2x16 rounds toward zero, as the lane-0 evaluator's does: a harness that leaned on it
    // differed from the reference by one bit in 1446 of the title's pixel programs on an RX 7900 XTX.
    use crate::harness::instructions::{Reference, Runs, Start};
    use crate::harness::{PUSH_BUDGET, PUSH_DWORDS, PUSH_IN, PUSH_OUT};
    use Arg::{Code, Lit, V};
    const IN: u64 = 0x1000_0000;
    const OUT: u64 = 0x3000_0000;
    let mut wrong = Vec::new();
    for (float_mode, rounding) in [(0xC0, "nearest"), (0xCC, "toward zero")] {
        for coord in [0x3e80_0000u32, 0x3f00_0000, 0x3f40_0000, 0x3f80_0000, 0x4000_0000, 0x4040_0000, 0xbf00_0000, 0x3dcc_cccd] {
            for high in [false, true] {
                let body = program(&[
                    assemble("v_mov_b32", Some(V(1)), &[Lit(coord)], Mods::default()).unwrap(),
                    assemble("v_mov_b32", Some(V(2)), &[Lit(0x3c00)], Mods::default()).unwrap(),
                    assemble("v_mov_b32", Some(V(4)), &[Lit(0x5555_aaaa)], Mods::default()).unwrap(),
                    assemble("v_interp_p2_f16", Some(V(4)), &[Code(0x2), V(1), V(2)], Mods { opsel: if high { 8 } else { 0 }, ..Mods::default() }).unwrap(),
                ]);
                let want = Reference.run(&body, &Start { float_mode, ..Start::default() }).unwrap().v[4][0];
                let opts = ShaderOptions {
                    stage: ShaderStage::Compute, wave64: true, vgprs: 16, workgroup_size: [64, 1, 1], float_mode,
                    harness: Some(Mode { trace: false, block: None, loads: None }), ..ShaderOptions::default()
                };
                let compiled = translate_gfx10_to_spirv(&body, &opts).unwrap();
                assert_spirv_valid(&compiled.as_bytes());
                let layout = crate::harness::Layout::of(&crate::gfx10::exec::Program::new(&body, true).unwrap().with_vgprs(16));
                let mut push = vec![0u32; PUSH_DWORDS as usize];
                push[PUSH_IN as usize] = IN as u32;
                push[PUSH_OUT as usize] = OUT as u32;
                push[PUSH_BUDGET as usize] = 1 << 20;
                // exec, the first sgprs of the input, all on.
                let mut mem: HashMap<u64, u32> = (0..layout.in_dwords() as u64).map(|i| (IN + 4 * i, if i < 2 { u32::MAX } else { 0 })).collect();
                eval_spirv_lane0_traced_with_push(&compiled.words, &push, &mut mem);
                let at = layout.sgprs.len() + 1 + layout.vgprs.iter().position(|&r| r == 4).unwrap();
                let got = mem[&(OUT + 4 * at as u64)];
                if got != want {
                    wrong.push(format!("{rounding} coord {coord:#010x} high {high}: {got:#010x}, interpreter {want:#010x}"));
                }
            }
        }
    }
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn explicit_mixed_half_fma_requires_driver_support() {
    use Arg::V;
    let code = program(&[
        assemble("v_fma_f32", Some(V(0)), &[V(1), V(2), V(3)], Mods::default()).unwrap(),
        assemble("v_fma_mixlo_f16", Some(V(4)), &[V(1), V(2), V(3)], Mods::default()).unwrap(),
        assemble("v_fma_mixhi_f16", Some(V(5)), &[V(1), V(2), V(3)], Mods { clamp: true, ..Mods::default() }).unwrap(),
    ]);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1],
        harness: Some(Mode { trace: false, block: None, loads: None }), ..ShaderOptions::default()
    };
    let fallback = translate_gfx10_to_spirv(&code, &opts).unwrap();
    let native = translate_gfx10_to_spirv(&code, &ShaderOptions { target: Target { native_mix_f16: true, ..opts.target }, ..opts.clone() }).unwrap();
    let valid = translate_gfx10_to_spirv(&code, &ShaderOptions {
        target: Target { native_mix_f16: true, ..opts.target }, strip_custom_ext_for_validation: true, ..opts
    }).unwrap();
    assert!(find_ext_inst_word_counts(&fallback.words, RADV_ALU_EXT_NAME).is_empty());
    assert_eq!(find_ext_inst_word_counts(&native.words, RADV_ALU_EXT_NAME), [(RADV_ALU_MIX_F16, 8), (RADV_ALU_MIX_F16 + 2, 8)]);
    assert!(find_ext_inst_word_counts(&valid.words, RADV_ALU_EXT_NAME).is_empty());
    assert_spirv_valid(&valid.as_bytes());
}

#[test]
fn the_turns_function_is_called_once_per_instruction_and_leaves_a_written_register_as_it_was() {
    // Where the host's compiler has no turns, the first `v_sin` / `v_cos` writes the module's
    // `turns` function. A register written before it (`v5` here) must still hold its value
    // after it, so writing the function must not disturb the entry function under it.
    use Arg::V;
    let code = program(&[
        assemble("v_mov_b32", Some(V(5)), &[Arg::Lit(0x3F80_0000)], Mods::default()).unwrap(),
        assemble("v_sin_f32", Some(V(0)), &[V(4)], Mods::default()).unwrap(),
        assemble("v_cos_f32", Some(V(1)), &[V(5)], Mods::default()).unwrap(),
        assemble("v_mov_b32", Some(V(2)), &[Arg::Lit(0x2000_0000)], Mods::default()).unwrap(),
        assemble("v_mov_b32", Some(V(3)), &[Arg::Lit(0)], Mods::default()).unwrap(),
        vec![0xDC70_8000, 0x007D_0502], // global_store_dword v[2:3], v5, off
    ]);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1],
        target: Target { turns: false, ..Target::default() },
        strip_custom_ext_for_validation: true,
        ..ShaderOptions::default()
    };
    let lowered = translate_gfx10_to_spirv(&code, &opts).unwrap();
    let calls = spirv_insts(&lowered.words).iter().filter(|(op, _)| *op == OP_FUNCTION_CALL).count();
    assert_eq!(calls, 2, "one call of `turns` per instruction");
    assert_spirv_valid(&lowered.as_bytes());
    let mut mem = HashMap::new();
    eval_spirv_lane0_traced(&lowered.words, &mut mem);
    assert_eq!(mem[&0x2000_0000], 0x3F80_0000, "v5 as written before the call");
}

#[test]
fn turns_are_radvs_instructions_only_where_the_hosts_compiler_has_them() {
    use Arg::V;
    let code = program(&[
        assemble("v_sin_f32", Some(V(0)), &[V(4)], Mods::default()).unwrap(),
        assemble("v_cos_f32", Some(V(1)), &[V(4)], Mods::default()).unwrap(),
        assemble("v_sin_f16", Some(V(2)), &[V(4)], Mods::default()).unwrap(),
        assemble("v_cos_f16", Some(V(3)), &[V(4)], Mods::default()).unwrap(),
    ]);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1],
        harness: Some(Mode { trace: false, block: None, loads: None }), ..ShaderOptions::default()
    };
    let native = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_eq!(
        find_ext_inst_word_counts(&native.words, RADV_ALU_EXT_NAME),
        [(RADV_ALU_SIN_TURNS, 6), (RADV_ALU_COS_TURNS, 6), (RADV_ALU_SIN_TURNS, 6), (RADV_ALU_COS_TURNS, 6)]
    );
    // Without them each is 32-bit double-single arithmetic on an angle rounded to its whole turns
    // once, to subtract them, through no `Sin` or `Cos` of the host's, and nothing of it is contracted.
    let lowered = translate_gfx10_to_spirv(&code, &ShaderOptions { target: Target { turns: false, ..opts.target }, ..opts.clone() }).unwrap();
    assert!(find_ext_inst_word_counts(&lowered.words, RADV_ALU_EXT_NAME).is_empty());
    let host = find_ext_inst_word_counts(&lowered.words, "GLSL.std.450");
    let count = |inst| host.iter().filter(|&&(found, _)| found == inst).count();
    assert_eq!((count(GLSL_ROUND_EVEN), count(GLSL_SIN), count(GLSL_COS)), (4, 0, 0));
    let plain = translate_gfx10_to_spirv(&program(&[]), &ShaderOptions { target: Target { turns: false, ..opts.target }, ..opts }).unwrap();
    let insts = |words: &[u32], which: &[u32]| spirv_insts(words).iter().filter(|(op, _)| which.contains(op)).count();
    let arithmetic = insts(&lowered.words, &[OP_F_ADD, OP_F_SUB, OP_F_MUL, OP_F_CONVERT])
        - insts(&plain.words, &[OP_F_ADD, OP_F_SUB, OP_F_MUL, OP_F_CONVERT])
        + count(GLSL_FMA);
    let uncontracted = |words: &[u32]| spirv_insts(words).iter().filter(|(op, operands)| *op == OP_DECORATE && operands[1] == DEC_NO_CONTRACTION).count();
    assert_eq!(uncontracted(&lowered.words) - uncontracted(&plain.words), arithmetic);
    assert_spirv_valid(&lowered.as_bytes());
}

#[test]
fn a_gfx11_host_flushes_mixed_fma_denormals_in_software_unless_told_its_hardware_does() {
    use Arg::V;
    // One select per f32 operand is the software flush; a half operand has none.
    let selects = |host_gfx, gfx11_mix_flushes_denormals, opsel_hi| {
        let code = program(&[assemble("v_fma_mix_f32", Some(V(0)), &[V(1), V(2), V(3)], Mods { opsel_hi, ..Mods::default() }).unwrap()]);
        let words = translate_gfx10_to_spirv(&code, &ShaderOptions {
            stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1], target: Target { gfx: host_gfx, gfx11_mix_flushes_denormals, ..Target::default() },
            harness: Some(Mode { trace: false, block: None, loads: None }), ..ShaderOptions::default()
        }).unwrap().words;
        spirv_insts(&words).iter().filter(|&&(op, _)| op == OP_SELECT).count()
    };
    for (opsel_hi, f32_operands) in [(0u8, 3), (0b101, 1), (0b111, 0)] {
        let told = selects(HostGfx::Gfx11, true, opsel_hi);
        assert_eq!(selects(HostGfx::Gfx11, false, opsel_hi), told + f32_operands, "GFX11.5 and GFX11.7: opsel_hi={opsel_hi:#b}");
        // The option is a GFX11 host's alone: the other two never flush in software.
        for host in [HostGfx::Gfx10_3, HostGfx::Gfx12] {
            assert_eq!(selects(host, false, opsel_hi), told, "{host:?}: opsel_hi={opsel_hi:#b}");
            assert_eq!(selects(host, true, opsel_hi), told, "{host:?}: opsel_hi={opsel_hi:#b}");
        }
    }
}

#[test]
fn f32_to_integer_is_one_radv_instruction_where_the_host_has_it() {
    use Arg::V;
    let code = program(&[
        assemble("v_cvt_i32_f32", Some(V(0)), &[V(1)], Mods::default()).unwrap(),
        assemble("v_cvt_u32_f32", Some(V(2)), &[V(1)], Mods::default()).unwrap(),
    ]);
    let opts = ShaderOptions { target: Target { f2i_sat: true, ..Target::default() }, ..ShaderOptions::default() };
    let words = |opts: &ShaderOptions| translate_gfx10_to_spirv(&code, opts).unwrap();
    let converts = |module: &[u32]| spirv_insts(module).iter().filter(|&&(op, _)| op == OP_CONVERT_F_TO_S || op == OP_CONVERT_F_TO_U).count();
    let native = words(&opts).words;
    assert_eq!(find_ext_inst_word_counts(&native, RADV_ALU_EXT_NAME), [(RADV_ALU_F2I32_SAT, 6), (RADV_ALU_F2U32_SAT, 6)]);
    assert_eq!(converts(&native), 0);
    for other in [
        ShaderOptions { target: Target::default(), ..opts.clone() },
        ShaderOptions { strip_custom_ext_for_validation: true, ..opts.clone() },
    ] {
        let module = words(&other);
        assert!(find_ext_inst_word_counts(&module.words, RADV_ALU_EXT_NAME).is_empty());
        assert_eq!(converts(&module.words), 2);
    }
}

#[test]
fn per_vertex_p2_follows_a_change_of_half_rounding() {
    // Both P2s take explicit J and accumulator operands, not a linked pair
    // with P1. Keep both exports so neither rounding mode can be dropped.
    let code = program(&[
        vec![0x7e00_02f3],
        vec![0x7e02_02ff, 0x3280_0000],
        vec![0x7e04_02ff, 0xcafe_0000],
        vec![0x7e06_02ff, 0xcafe_0000],
        vec![0xd75a_0002, 0x0402_0200], // v_interp_p2_f16 v2, v1, attr0.x, v0
        vec![0xba80_0881, 3], // s_setreg_imm32_b32 hwreg(HW_REG_MODE, 2, 2), 3
        vec![0xd75a_0003, 0x0402_0200], // v_interp_p2_f16 v3, v1, attr0.x, v0
        vec![0xf800_180f, 0x0200_0302], // exp mrt0 v2, v3, v0, v2 done vm
    ]);
    let opts = ShaderOptions {
        stage: ShaderStage::Pixel,
        wave64: false,
        target: Target { native_mix_f16: true, ..Target::default() },
        float_mode: 0xc0,
        ..ShaderOptions::default()
    };
    let native = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_eq!(
        find_ext_inst_word_counts(&native.words, RADV_ALU_EXT_NAME),
        [(RADV_ALU_MIX_F16, 8), (RADV_ALU_MIX_F16 + 1, 8)],
    );
    let portable = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions { strip_custom_ext_for_validation: true, ..opts },
    ).unwrap();
    assert!(find_ext_inst_word_counts(&portable.words, RADV_ALU_EXT_NAME).is_empty());
    assert_spirv_valid(&portable.as_bytes());
}

#[test]
fn native_rtz_interpolation_keeps_nearest_subtraction_local() {
    use super::rounding::{execution, Rounds};
    let set = |mode| vec![0xba80_0881, mode];
    let p2 = vec![0xd75a_0003, 0x0402_0200];
    let sub = vec![0x661c_0903];
    let cfg = super::cfg::Cfg::build(&program(&[set(3), p2.clone(), set(0), sub.clone()]), false, 0).unwrap();
    let (host_rtz, local) = execution(&cfg, 0xc0, true);
    assert!(host_rtz);
    assert_eq!(local.len(), 1);
    assert_eq!(local.get(&24), Some(&Rounds::NearestSub));
    assert!(!execution(&cfg, 0xc0, false).0);

    let cfg = super::cfg::Cfg::build(&program(&[set(3), p2.clone(), set(0), sub, p2]), false, 0).unwrap();
    assert!(!execution(&cfg, 0xc0, true).0);
}

#[derive(Clone)]
struct Ids<T>(Vec<Option<T>>);

impl<T> Ids<T> {
    fn new(bound: u32) -> Self where T: Clone {
        Self(vec![None; bound as usize])
    }

    fn insert(&mut self, id: u32, value: T) {
        self.0[id as usize] = Some(value);
    }

    fn get(&self, id: &u32) -> Option<&T> {
        self.0[*id as usize].as_ref()
    }
}

impl<T> std::ops::Index<&u32> for Ids<T> {
    type Output = T;

    fn index(&self, id: &u32) -> &T {
        self.get(id).unwrap_or_else(|| panic!("undefined SPIR-V id {id}"))
    }
}

/// One component of a value in `eval_spirv_lane0`: its bits, and whether the host may give other
/// bits for it. That is a result SPIR-V leaves undefined (a shift by the width or more, a float
/// conversion out of range, a bitfield past the word, an index past the end) or to the
/// implementation (a NaN through `unpackHalf2x16`/`packHalf2x16`, `OpFConvert` or `packSnorm2x16`,
/// a denormal in f32 arithmetic, which the module's float controls do not fix). A `select` of a
/// defined operand is defined.
/// A denormal f32 result is undefined in its mantissa alone: the host keeps it or flushes it to a
/// zero of the same sign, so a mask of its sign and exponent is defined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Lane0 {
    bits: u64,
    unknown_bits: u64,
}

impl Lane0 {
    fn new(bits: u64, undefined: bool) -> Self {
        Self { bits, unknown_bits: if undefined { u64::MAX } else { 0 } }
    }

    fn undefined(self) -> bool {
        self.unknown_bits != 0
    }

    fn taint(self, undefined: bool) -> Self {
        if undefined { Self::new(self.bits, true) } else { self }
    }
}

#[derive(Clone, Copy, Debug)]
enum Ty {
    Bool,
    Int(u32),
    Float(u32),
    Vector(u32, u32),
    Array(u32, u64),
    Struct(u32),
    Pointer(u32),
    Other,
}

/// f32 arithmetic is IEEE single precision, round to nearest even, with `Fma` fused as the
/// AMD host does it; group operations act as one lane where every lane agrees. Refuses a module
/// that stores a value the host may give differently (`Lane0::undefined`): rather than pick an
/// answer for the driver.
fn eval_spirv_lane0(words: &[u32], mem: &mut HashMap<u64, u32>) {
    eval_spirv_lane0_with_push(words, &[], mem);
}

fn eval_spirv_lane0_with_push(words: &[u32], push: &[u32], mem: &mut HashMap<u64, u32>) {
    let undefined = eval_spirv_lane0_traced_with_push(words, push, mem);
    assert!(undefined.is_empty(), "undefined: the host may store other bytes at {undefined:#x?}");
}

fn eval_spirv_lane0_traced(words: &[u32], mem: &mut HashMap<u64, u32>) -> BTreeSet<u64> {
    eval_spirv_lane0_traced_with_push(words, &[], mem)
}

thread_local! {
    /// The size of the title's space in the evaluated module's globals; 0 where a test has none.
    static EVAL_SPACE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The physical loads the evaluator makes, address and bytes, where a test asks for them.
    static EVAL_LOADS: std::cell::RefCell<Option<Vec<(u64, u64)>>> = const { std::cell::RefCell::new(None) };
}

fn eval_spirv_lane0_traced_with_push(words: &[u32], push: &[u32], mem: &mut HashMap<u64, u32>) -> BTreeSet<u64> {
    let insts = spirv_insts(words);
    let mut types: Ids<Ty> = Ids::new(words[3]);
    let mut ty_of: Ids<u32> = Ids::new(words[3]);
    let mut vals: Ids<Vec<Lane0>> = Ids::new(words[3]);
    let mut global_vars: HashMap<u32, u32> = HashMap::new();
    let mut global_inits: HashMap<u32, u32> = HashMap::new();
    let mut classes: HashMap<u32, u32> = HashMap::new();
    let mut glsl = None;
    let mut raw_desc = None;
    let mut fn_start = None;
    let mut fn_end = None;
    let mut functions: HashMap<u32, usize> = HashMap::new();
    let mut entry = None;
    let def = |bits: u64| Lane0::new(bits, false);
    let mut rtz_widths: BTreeSet<u32> = BTreeSet::new();
    let mut rtz_results: BTreeSet<u32> = BTreeSet::new();

    for (idx, &(op, a)) in insts.iter().enumerate() {
        match op {
            OP_EXECUTION_MODE if a[1] == EXEC_MODE_ROUNDING_MODE_RTZ => {
                rtz_widths.insert(a[2]);
            }
            OP_DECORATE if a[1] == DEC_FP_ROUNDING_MODE => {
                assert_eq!(a[2], FP_ROUNDING_MODE_RTZ, "only toward zero is modelled");
                rtz_results.insert(a[0]);
            }
            OP_EXT_INST_IMPORT => {
                let name: Vec<u8> = a[1..].iter().flat_map(|w| w.to_le_bytes()).take_while(|&b| b != 0).collect();
                if name == b"GLSL.std.450" {
                    glsl = Some(a[0]);
                } else if name == b"RADV.raw_desc" {
                    raw_desc = Some(a[0]);
                }
            }
            OP_TYPE_BOOL => {
                types.insert(a[0], Ty::Bool);
            }
            OP_TYPE_INT => {
                types.insert(a[0], Ty::Int(a[1]));
            }
            OP_TYPE_FLOAT => {
                types.insert(a[0], Ty::Float(a[1]));
            }
            OP_TYPE_VECTOR => {
                types.insert(a[0], Ty::Vector(a[1], a[2]));
            }
            OP_TYPE_ARRAY => {
                let len = vals[&a[2]][0].bits;
                types.insert(a[0], Ty::Array(a[1], len));
            }
            OP_TYPE_STRUCT => {
                types.insert(a[0], Ty::Struct(a[1]));
            }
            OP_TYPE_POINTER => {
                types.insert(a[0], Ty::Pointer(a[2]));
                classes.insert(a[0], a[1]);
            }
            OP_CONSTANT => {
                let val = if a.len() >= 4 { u64::from(a[2]) | (u64::from(a[3]) << 32) } else { u64::from(a[2]) };
                vals.insert(a[1], vec![def(val)]);
                ty_of.insert(a[1], a[0]);
            }
            OP_CONSTANT_TRUE | OP_CONSTANT_FALSE => {
                vals.insert(a[1], vec![def(u64::from(op == OP_CONSTANT_TRUE))]);
                ty_of.insert(a[1], a[0]);
            }
            OP_CONSTANT_COMPOSITE => {
                let parts = a[2..].iter().flat_map(|id| vals[id].iter().copied()).collect();
                vals.insert(a[1], parts);
                ty_of.insert(a[1], a[0]);
            }
            OP_CONSTANT_NULL => {
                ty_of.insert(a[1], a[0]);
            }
            OP_VARIABLE if fn_start.is_none() => {
                global_vars.insert(a[1], a[0]);
                if let Some(&init) = a.get(3) {
                    global_inits.insert(a[1], init);
                }
            }
            OP_FUNCTION => {
                fn_start = Some(idx);
                functions.insert(a[1], idx);
            }
            OP_FUNCTION_END if fn_start.is_some() => {
                fn_end = Some(idx);
            }
            OP_ENTRY_POINT => entry = Some(a[1]),
            _ => {}
        }
    }
    fn count(types: &Ids<Ty>, ty: u32) -> usize {
        match types.get(&ty).copied().unwrap_or(Ty::Other) {
            Ty::Vector(_, n) => n as usize,
            Ty::Array(elem, n) => n as usize * count(types, elem),
            _ => 1,
        }
    }
    fn bits_of(types: &Ids<Ty>, ty: u32) -> u32 {
        match types.get(&ty).copied().unwrap_or(Ty::Other) {
            Ty::Int(w) | Ty::Float(w) => w,
            Ty::Bool => 1,
            Ty::Vector(c, _) => bits_of(types, c),
            other => panic!("no width for {other:?}"),
        }
    }
    for (op, a) in insts.iter() {
        if *op == OP_CONSTANT_NULL {
            let n = count(&types, a[0]);
            vals.insert(a[1], vec![def(0); n]);
        }
    }
    let mask = |w: u32| if w >= 64 { u64::MAX } else { (1u64 << w) - 1 };
    let sext = |x: u64, w: u32| if w >= 64 { x as i64 } else { ((x << (64 - w)) as i64) >> (64 - w) };
    // An f32 operand, unless it is a denormal: whether the host flushes those is its own choice.
    let f32_of = |x: Lane0| -> Option<f32> {
        let bits = x.bits as u32;
        (!x.undefined() && !(bits & 0x7f80_0000 == 0 && bits & 0x007f_ffff != 0)).then(|| f32::from_bits(bits))
    };
    let f32_out = |f: f32| -> Lane0 {
        let bits = f.to_bits();
        Lane0 { bits: u64::from(bits), unknown_bits: if f.is_subnormal() { u64::from(bits & 0x007f_ffff) } else { 0 } }
    };
    // The same for f64: the translation's 64-bit steps never meet a denormal on purpose.
    let f64_of = |x: Lane0| -> Option<f64> { (!x.undefined() && !f64::from_bits(x.bits).is_subnormal()).then(|| f64::from_bits(x.bits)) };
    let f64_out = |f: f64| -> Lane0 { Lane0::new(f.to_bits(), f.is_subnormal()) };
    let float_of = |x: Lane0, w: u32| if w == 64 { f64_of(x) } else { f32_of(x).map(f64::from) };

    let _ = (fn_start.expect("entry function"), fn_end.expect("function end"));
    let body = &insts[..];
    let mut labels: HashMap<u32, usize> = HashMap::new();
    for (idx, &(op, a)) in body.iter().enumerate() {
        if op == OP_LABEL {
            labels.insert(a[0], idx);
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Ptr {
        Local { var: u32, at: usize, ty: u32 },
        Phys { addr: u64, ty: u32 },
        Push(usize),
        Globals(u64),
        Input,
    }

    let mut locals: HashMap<u32, Vec<Lane0>> = HashMap::new();
    let mut ptrs: Ids<Ptr> = Ids::new(words[3]);
    for (&id, &ptr_ty) in &global_vars {
        let Ty::Pointer(pointee) = types[&ptr_ty] else { panic!("variable of no pointer type") };
        if matches!(classes[&ptr_ty], SC_WORKGROUP | SC_PRIVATE) {
            let init = global_inits.get(&id).map_or_else(|| vec![def(0); count(&types, pointee)], |init| vals[init].clone());
            locals.insert(id, init);
            ptrs.insert(id, Ptr::Local { var: id, at: 0, ty: pointee });
        } else if classes[&ptr_ty] == SC_PUSH_CONSTANT {
            ptrs.insert(id, Ptr::Push(0));
        } else if classes[&ptr_ty] == SC_UNIFORM {
            ptrs.insert(id, Ptr::Globals(0));
        } else {
            ptrs.insert(id, Ptr::Input);
        }
    }
    let mut undefined_bytes: BTreeSet<u64> = BTreeSet::new();
    let mut pc = functions[&entry.expect("entry point")] + 1;
    let mut calls: Vec<(usize, u32, u32, u32)> = Vec::new();
    let mut cur_label = 0u32;
    let mut prev_label = 0u32;
    let mut steps = 0usize;

    // Without an arena, a load nobody mapped is a fault. An arena answers at every address, with
    // bytes the test did not choose: they are undefined.
    let mapped = |mem: &HashMap<u64, u32>, at: u64| mem.contains_key(&(at & !3));
    let read_byte = |mem: &HashMap<u64, u32>, at: u64| -> u8 {
        let word = match mem.get(&(at & !3)) {
            Some(&word) => word,
            None if EVAL_SPACE.get() != 0 => 0x5ca1_ab1e,
            None => panic!("unmapped phys load at {at:#x}"),
        };
        (word >> (8 * (at & 3))) as u8
    };

    while pc < body.len() {
        steps += 1;
        assert!(steps < 1_000_000, "SPIR-V evaluator did not terminate");
        let (op, a) = body[pc];
        pc += 1;
        let v = |id: &u32| -> &[Lane0] { vals.get(id).unwrap_or_else(|| panic!("unknown value {id}")) };
        let s = |id: &u32| -> Lane0 { v(id)[0] };
        let map2 = |x: &u32, y: &u32, f: &dyn Fn(u64, u64) -> Option<u64>| -> Vec<Lane0> {
            let (x, y) = (v(x), v(y));
            x.iter()
                .zip(y.iter().cycle())
                .map(|(p, q)| match f(p.bits, q.bits) {
                    Some(bits) => Lane0::new(bits, p.undefined() || q.undefined()),
                    None => Lane0::new(0, true),
                })
                .collect()
        };
        let map1 = |x: &u32, f: &dyn Fn(u64) -> Option<u64>| -> Vec<Lane0> {
            v(x).iter()
                .map(|p| match f(p.bits) {
                    Some(bits) => Lane0::new(bits, p.undefined()),
                    None => Lane0::new(0, true),
                })
                .collect()
        };
        let rw = |id: u32| bits_of(&types, id);
        let result = |vals: &mut Ids<Vec<Lane0>>, ty_of: &mut Ids<u32>, mut r: Vec<Lane0>| {
            let keep = mask(bits_of(&types, a[0]));
            for c in &mut r {
                c.bits &= keep;
                c.unknown_bits &= keep;
            }
            vals.insert(a[1], r);
            ty_of.insert(a[1], a[0]);
        };
        match op {
            OP_LABEL => {
                cur_label = a[0];
            }
            OP_SELECTION_MERGE | OP_LOOP_MERGE | OP_MEMORY_BARRIER | OP_CONTROL_BARRIER => {}
            OP_VARIABLE => {
                let Ty::Pointer(pointee) = types[&a[0]] else { panic!("variable of no pointer type") };
                let init = match a.get(3) {
                    Some(id) => v(id).to_vec(),
                    None => vec![def(0); count(&types, pointee)],
                };
                locals.insert(a[1], init);
                ptrs.insert(a[1], Ptr::Local { var: a[1], at: 0, ty: pointee });
            }
            OP_ACCESS_CHAIN => {
                let mut ptr = *ptrs.get(&a[2]).unwrap_or_else(|| panic!("unknown pointer {}", a[2]));
                for index in &a[3..] {
                    let i = s(index);
                    assert!(!i.undefined(), "access chain by an undefined index");
                    ptr = match ptr {
                        Ptr::Local { var, at, ty } => match types[&ty] {
                            Ty::Array(elem, n) => {
                                assert!(i.bits < n, "array index {} past {n}", i.bits);
                                Ptr::Local { var, at: at + i.bits as usize * count(&types, elem), ty: elem }
                            }
                            Ty::Vector(c, n) => {
                                assert!(i.bits < u64::from(n), "vector index {} past {n}", i.bits);
                                Ptr::Local { var, at: at + i.bits as usize, ty: c }
                            }
                            other => panic!("access chain into {other:?}"),
                        },
                        // A block's member 0, at offset 0: the only one the translation names.
                        Ptr::Phys { addr, ty } => match types[&ty] {
                            Ty::Struct(member) if i.bits == 0 => Ptr::Phys { addr, ty: member },
                            other => panic!("access chain into physical {other:?} by {}", i.bits),
                        },
                        Ptr::Push(at) => Ptr::Push(at + i.bits as usize),
                        Ptr::Globals(_) => Ptr::Globals(i.bits),
                        Ptr::Input => Ptr::Input,
                    };
                }
                ptrs.insert(a[1], ptr);
            }
            OP_CONVERT_U_TO_PTR => {
                let addr = s(&a[2]);
                assert!(!addr.undefined(), "pointer from an undefined address");
                let Ty::Pointer(pointee) = types[&a[0]] else { panic!("conversion to no pointer type") };
                ptrs.insert(a[1], Ptr::Phys { addr: addr.bits, ty: pointee });
            }
            OP_LOAD => {
                let ptr = *ptrs.get(&a[2]).unwrap_or_else(|| panic!("unknown ptr {}", a[2]));
                let n = count(&types, a[0]);
                let loaded = match ptr {
                    Ptr::Local { var, at, .. } => locals[&var][at..at + n].to_vec(),
                    Ptr::Phys { addr, .. } => {
                        let bytes = (rw(a[0]) / 8) as u64;
                        EVAL_LOADS.with_borrow_mut(|loads| loads.iter_mut().for_each(|l| l.push((addr, bytes * n as u64))));
                        (0..n as u64)
                            .map(|k| {
                                let first = addr + k * bytes;
                                let bits = (0..bytes).fold(0u64, |w, b| w | u64::from(read_byte(mem, first + b)) << (8 * b));
                                let undefined = (0..bytes).any(|b| undefined_bytes.contains(&(first + b)) || !mapped(mem, first + b));
                                Lane0::new(bits, undefined)
                            })
                            .collect()
                    }
                    Ptr::Push(at) => (0..n).map(|k| def(u64::from(push.get(at + k).copied().unwrap_or(0)))).collect(),
                    // member 1 is the space's size; the arena starts at 0
                    Ptr::Globals(member) => vec![def(if member == 1 { EVAL_SPACE.get() } else { 0 }); n],
                    Ptr::Input => vec![def(0); n],
                };
                vals.insert(a[1], loaded);
                ty_of.insert(a[1], a[0]);
            }
            OP_STORE => {
                let ptr = *ptrs.get(&a[0]).unwrap_or_else(|| panic!("unknown ptr {}", a[0]));
                let value = v(&a[1]).to_vec();
                match ptr {
                    Ptr::Local { var, at, .. } => {
                        locals.get_mut(&var).unwrap()[at..at + value.len()].copy_from_slice(&value);
                    }
                    Ptr::Phys { addr, ty } => {
                        let bytes = (bits_of(&types, ty) / 8) as u64;
                        for (k, c) in value.iter().enumerate() {
                            for b in 0..bytes {
                                let at = addr + k as u64 * bytes + b;
                                let word = mem.entry(at & !3).or_insert(0);
                                let shift = 8 * (at & 3);
                                *word = *word & !(0xff << shift) | (((c.bits >> (8 * b)) & 0xff) as u32) << shift;
                                if c.undefined() {
                                    undefined_bytes.insert(at);
                                } else {
                                    undefined_bytes.remove(&at);
                                }
                            }
                        }
                    }
                    Ptr::Push(_) | Ptr::Globals(_) | Ptr::Input => {}
                }
            }
            OP_U_CONVERT => {
                let r = v(&a[2]).to_vec();
                result(&mut vals, &mut ty_of, r);
            }
            OP_S_CONVERT => {
                let from = rw(ty_of[&a[2]]);
                let r = map1(&a[2], &|x| Some(sext(x, from) as u64));
                result(&mut vals, &mut ty_of, r);
            }
            OP_BITCAST => {
                // The bits in order, low component first, cut to the result's components: a
                // register pair's vec2 of u32 and its u64 both ways, among others.
                let from = rw(ty_of[&a[2]]);
                let to = rw(a[0]);
                let src = v(&a[2]);
                let n = count(&types, a[0]);
                let r = if from == to {
                    src.to_vec()
                } else {
                    let bit = |k: u32| {
                        let c = src[(k / from) as usize];
                        (c.bits >> (k % from) & 1, c.undefined())
                    };
                    (0..n as u32)
                        .map(|j| {
                            (0..to).fold(def(0), |acc, k| {
                                let (b, u) = bit(j * to + k);
                                Lane0::new(acc.bits | b << k, acc.undefined() || u)
                            })
                        })
                        .collect()
                };
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_COMPOSITE_EXTRACT => {
                assert_eq!(a.len(), 4, "nested composite extract");
                let src = v(&a[2]);
                let r = src.get(a[3] as usize).copied().unwrap_or_else(|| panic!("extract {} of {}", a[3], src.len()));
                vals.insert(a[1], vec![r]);
                ty_of.insert(a[1], a[0]);
            }
            OP_COMPOSITE_INSERT => {
                assert_eq!(a.len(), 5, "nested composite insert");
                let mut r = v(&a[3]).to_vec();
                r[a[4] as usize] = s(&a[2]);
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_COMPOSITE_CONSTRUCT => {
                let r = a[2..].iter().flat_map(|id| v(id).iter().copied()).collect();
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_VECTOR_EXTRACT_DYNAMIC => {
                let src = v(&a[2]);
                let i = s(&a[3]);
                let r = match src.get(i.bits as usize) {
                    Some(&c) if !i.undefined() => c,
                    _ => Lane0::new(0, true),
                };
                vals.insert(a[1], vec![r]);
                ty_of.insert(a[1], a[0]);
            }
            OP_VECTOR_SHUFFLE => {
                let (x, y) = (v(&a[2]), v(&a[3]));
                let both: Vec<Lane0> = x.iter().chain(y.iter()).copied().collect();
                let r = a[4..].iter().map(|&k| both.get(k as usize).copied().unwrap_or(Lane0::new(0, true))).collect();
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_BITWISE_AND => {
                let r = v(&a[2])
                    .iter()
                    .zip(v(&a[3]))
                    .map(|(p, q)| Lane0 {
                        bits: p.bits & q.bits,
                        unknown_bits: (p.unknown_bits & (q.bits | q.unknown_bits)) | (q.unknown_bits & p.bits),
                    })
                    .collect();
                result(&mut vals, &mut ty_of, r);
            }
            OP_I_ADD | OP_I_SUB | OP_I_MUL | OP_BITWISE_OR | OP_BITWISE_XOR | OP_U_DIV | OP_U_MOD => {
                let r = map2(&a[2], &a[3], &|x, y| match op {
                    OP_I_ADD => Some(x.wrapping_add(y)),
                    OP_I_SUB => Some(x.wrapping_sub(y)),
                    OP_I_MUL => Some(x.wrapping_mul(y)),
                    OP_BITWISE_OR => Some(x | y),
                    OP_BITWISE_XOR => Some(x ^ y),
                    OP_U_DIV => x.checked_div(y),
                    _ => x.checked_rem(y),
                });
                result(&mut vals, &mut ty_of, r);
            }
            OP_U_MUL_EXTENDED => {
                let (x, y) = (s(&a[2]), s(&a[3]));
                let prod = u64::from(x.bits as u32) * u64::from(y.bits as u32);
                let undefined = x.undefined() || y.undefined();
                vals.insert(
                    a[1],
                    vec![
                        Lane0::new(prod & 0xFFFF_FFFF, undefined),
                        Lane0::new(prod >> 32, undefined),
                    ],
                );
                ty_of.insert(a[1], a[0]);
            }
            OP_S_MUL_EXTENDED => {
                let (x, y) = (s(&a[2]), s(&a[3]));
                let w = rw(ty_of[&a[2]]);
                let prod = i128::from(sext(x.bits, w)) * i128::from(sext(y.bits, w));
                let undefined = x.undefined() || y.undefined();
                vals.insert(a[1], vec![Lane0::new(prod as u64 & mask(w), undefined), Lane0::new((prod >> w) as u64 & mask(w), undefined)]);
                ty_of.insert(a[1], a[0]);
            }
            OP_I_ADD_CARRY | OP_I_SUB_BORROW => {
                let (x, y) = (s(&a[2]), s(&a[3]));
                let (lo, flag) = if op == OP_I_ADD_CARRY {
                    (x.bits as u32).overflowing_add(y.bits as u32)
                } else {
                    (x.bits as u32).overflowing_sub(y.bits as u32)
                };
                let undefined = x.undefined() || y.undefined();
                vals.insert(
                    a[1],
                    vec![
                        Lane0::new(u64::from(lo), undefined),
                        Lane0::new(u64::from(flag), undefined),
                    ],
                );
                ty_of.insert(a[1], a[0]);
            }
            OP_NOT => {
                let r = map1(&a[2], &|x| Some(!x));
                result(&mut vals, &mut ty_of, r);
            }
            OP_S_NEGATE => {
                let r = map1(&a[2], &|x| Some(x.wrapping_neg()));
                result(&mut vals, &mut ty_of, r);
            }
            OP_SHIFT_RIGHT_LOGICAL | OP_SHIFT_RIGHT_ARITHMETIC | OP_SHIFT_LEFT_LOGICAL => {
                let w = rw(a[0]);
                let r = map2(&a[2], &a[3], &|x, n| {
                    (n < u64::from(w)).then(|| match op {
                        OP_SHIFT_RIGHT_LOGICAL => x >> n,
                        OP_SHIFT_RIGHT_ARITHMETIC => (sext(x, w) >> n) as u64,
                        _ => x << n,
                    })
                });
                result(&mut vals, &mut ty_of, r);
            }
            OP_BITFIELD_U_EXTRACT | OP_BITFIELD_S_EXTRACT => {
                let w = rw(a[0]);
                let (off, n) = (s(&a[3]), s(&a[4]));
                let fits = off.bits + n.bits <= u64::from(w);
                let r = map1(&a[2], &|x| {
                    fits.then(|| {
                        let field = (x >> off.bits) & mask(n.bits as u32);
                        if op == OP_BITFIELD_S_EXTRACT && n.bits > 0 { sext(field, n.bits as u32) as u64 } else { field }
                    })
                });
                let r = r.into_iter().map(|c| c.taint(off.undefined() || n.undefined())).collect();
                result(&mut vals, &mut ty_of, r);
            }
            OP_BITFIELD_INSERT => {
                let w = rw(a[0]);
                let (off, n) = (s(&a[4]), s(&a[5]));
                let fits = off.bits + n.bits <= u64::from(w);
                let field = mask(n.bits as u32) << off.bits.min(63);
                let r = map2(&a[2], &a[3], &|base, ins| fits.then(|| base & !field | (ins << off.bits.min(63)) & field));
                let r = r.into_iter().map(|c| c.taint(off.undefined() || n.undefined())).collect();
                result(&mut vals, &mut ty_of, r);
            }
            OP_I_EQUAL | OP_I_NOT_EQUAL | OP_U_LESS_THAN | OP_U_LESS_THAN_EQUAL | OP_U_GREATER_THAN | OP_U_GREATER_THAN_EQUAL
            | OP_S_LESS_THAN | OP_S_LESS_THAN_EQUAL | OP_S_GREATER_THAN | OP_S_GREATER_THAN_EQUAL | OP_LOGICAL_AND
            | OP_LOGICAL_OR | OP_LOGICAL_EQUAL | OP_LOGICAL_NOT_EQUAL => {
                let w = rw(ty_of[&a[2]]);
                let r = map2(&a[2], &a[3], &|x, y| {
                    let (p, q) = (sext(x, w), sext(y, w));
                    Some(u64::from(match op {
                        OP_I_EQUAL | OP_LOGICAL_EQUAL => x == y,
                        OP_I_NOT_EQUAL | OP_LOGICAL_NOT_EQUAL => x != y,
                        OP_U_LESS_THAN => x < y,
                        OP_U_LESS_THAN_EQUAL => x <= y,
                        OP_U_GREATER_THAN => x > y,
                        OP_U_GREATER_THAN_EQUAL => x >= y,
                        OP_S_LESS_THAN => p < q,
                        OP_S_LESS_THAN_EQUAL => p <= q,
                        OP_S_GREATER_THAN => p > q,
                        OP_S_GREATER_THAN_EQUAL => p >= q,
                        OP_LOGICAL_AND => x != 0 && y != 0,
                        _ => x != 0 || y != 0,
                    }))
                });
                // A defined false decides an And, a defined true an Or, whatever the other side is.
                let decides = |c: &Lane0| !c.undefined() && (c.bits == 0) == (op == OP_LOGICAL_AND);
                let r = if matches!(op, OP_LOGICAL_AND | OP_LOGICAL_OR) {
                    r.into_iter()
                        .zip(v(&a[2]).iter().zip(v(&a[3])))
                        .map(|(c, (p, q))| if decides(p) || decides(q) { Lane0::new(u64::from(op == OP_LOGICAL_OR), false) } else { c })
                        .collect()
                } else {
                    r
                };
                result(&mut vals, &mut ty_of, r);
            }
            OP_LOGICAL_NOT => {
                let r = map1(&a[2], &|x| Some(u64::from(x == 0)));
                result(&mut vals, &mut ty_of, r);
            }
            OP_SELECT => {
                let cond = v(&a[2]);
                let (t, f) = (v(&a[3]), v(&a[4]));
                let r = if cond.len() == 1 {
                    let c = cond[0];
                    let picked = if c.bits != 0 { t } else { f };
                    picked.iter().map(|x| x.taint(c.undefined())).collect()
                } else {
                    cond.iter()
                        .zip(t.iter().zip(f))
                        .map(|(&c, (&tv, &fv))| {
                            let picked = if c.bits != 0 { tv } else { fv };
                            picked.taint(c.undefined())
                        })
                        .collect()
                };
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_CONVERT_U_TO_F | OP_CONVERT_S_TO_F => {
                let (to, from) = (rw(a[0]), rw(ty_of[&a[2]]));
                let r = v(&a[2])
                    .iter()
                    .copied()
                    .map(|c| {
                        let bits = match (op == OP_CONVERT_U_TO_F, to) {
                            (true, 32) => u64::from((c.bits as f32).to_bits()),
                            (false, 32) => u64::from((sext(c.bits, from) as f32).to_bits()),
                            (true, 64) => (c.bits as f64).to_bits(),
                            (false, 64) => (sext(c.bits, from) as f64).to_bits(),
                            (true, 16) => float_to_width(c.bits as f64, 16, false).expect("an integer is no NaN"),
                            (false, 16) => float_to_width(sext(c.bits, from) as f64, 16, false).expect("an integer is no NaN"),
                            _ => panic!("no conversion of an integer to a {to}-bit float"),
                        };
                        Lane0::new(bits, c.undefined())
                    })
                    .collect();
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_CONVERT_F_TO_U | OP_CONVERT_F_TO_S => {
                assert_eq!(rw(ty_of[&a[2]]), 32, "only f32 conversions are modelled");
                let w = rw(a[0]);
                let r = v(&a[2])
                    .iter()
                    .copied()
                    .map(|c| {
                        // Toward zero; a NaN or a value the type cannot hold is undefined.
                        let t = f32_of(c).map(|f| f64::from(f.trunc()));
                        let bits = t.and_then(|t| {
                            let (lo, hi) = if op == OP_CONVERT_F_TO_U {
                                (0.0, mask(w) as f64)
                            } else {
                                (-(2f64.powi(w as i32 - 1)), 2f64.powi(w as i32 - 1) - 1.0)
                            };
                            (t >= lo && t <= hi).then(|| (t as i64) as u64 & mask(w))
                        });
                        Lane0::new(bits.unwrap_or(0), bits.is_none())
                    })
                    .collect();
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_F_NEGATE => {
                let w = rw(a[0]);
                assert!(matches!(w, 16 | 32 | 64), "only f16, f32 and f64 negation is modelled");
                // A NaN's sign and payload are the host's: NVIDIA gives its canonical NaN.
                let nan = |b: u64| match w {
                    64 => b & 0x7fff_ffff_ffff_ffff > 0x7ff0_0000_0000_0000,
                    32 => b & 0x7fff_ffff > 0x7f80_0000,
                    _ => b & 0x7fff > 0x7c00,
                };
                let r = v(&a[2]).iter().map(|c| Lane0 { bits: c.bits ^ 1 << (w - 1), ..*c }.taint(nan(c.bits))).collect();
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_F_ADD | OP_F_SUB | OP_F_MUL if rw(a[0]) == 16 => {
                let toward_zero = rtz_widths.contains(&16);
                let half = |c: Lane0| half_to_f32_exact(c.bits as u16).filter(|_| !c.undefined()).map(|b| f64::from(f32::from_bits(b)));
                let r = v(&a[2])
                    .iter()
                    .zip(v(&a[3]))
                    .map(|(&p, &q)| {
                        half(p)
                            .zip(half(q))
                            .and_then(|(p, q)| float_to_width(double_arithmetic(op, p, q, false), 16, toward_zero))
                            .map_or(Lane0::new(0x7e00, true), |b| Lane0::new(b, false))
                    })
                    .collect();
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_F_ADD | OP_F_SUB | OP_F_MUL if rw(a[0]) == 64 => {
                let toward_zero = rtz_widths.contains(&64);
                let r = v(&a[2])
                    .iter()
                    .zip(v(&a[3]))
                    .map(|(&pl, &ql)| match (f64_of(pl), f64_of(ql)) {
                        (Some(p), Some(q)) => f64_out(double_arithmetic(op, p, q, toward_zero)),
                        _ => Lane0::new(0, true),
                    })
                    .collect();
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_F_CONVERT => {
                let (to, from) = (rw(a[0]), rw(ty_of[&a[2]]));
                let toward_zero = rtz_results.contains(&a[1]) || rtz_widths.contains(&to);
                let r = v(&a[2])
                    .iter()
                    .map(|&c| match (from, to) {
                        // A NaN's sign and payload are the host's in every direction.
                        _ if (from == 32 && f32_of(c).is_some_and(f32::is_nan)) || (from == 64 && f64_of(c).is_some_and(f64::is_nan)) => Lane0::new(0, true),
                        // Decorated or moded toward zero: one rounding the model can follow.
                        (32 | 64, _) if toward_zero => {
                            let bits = float_of(c, from).and_then(|x| float_to_width(x, to, true));
                            Lane0::new(bits.unwrap_or(0), bits.is_none())
                        }
                        (16, 32) => half_to_f32_exact(c.bits as u16).map_or(Lane0::new(0, true), |b| Lane0::new(u64::from(b), c.undefined())),
                        // An f32 no half holds rounds as the host's mode has it, taken as nearest
                        // even, which `Rounds::Host` relies on too.
                        (32, 16) => f32_of(c)
                            .and_then(|x| float_to_width(f64::from(x), 16, false))
                            .map_or(Lane0::new(0, true), |b| Lane0::new(b, false)),
                        (32, 64) => f32_of(c).map_or(Lane0::new(0, true), |f| f64_out(f64::from(f))),
                        (64, 32) => f64_of(c).map_or(Lane0::new(0, true), |f| f32_out(f as f32)),
                        other => panic!("FConvert {other:?} is not modelled"),
                    })
                    .collect();
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_F_ADD | OP_F_SUB | OP_F_MUL | OP_F_DIV => {
                assert_eq!(rw(a[0]), 32, "only f32 arithmetic and f64 add, sub and mul are modelled");
                let (x, y) = (v(&a[2]), v(&a[3]));
                let r = x
                    .iter()
                    .zip(y)
                    .map(|(&pl, &ql)| match (f32_of(pl), f32_of(ql)) {
                        // Vulkan bounds `OpFDiv` to 2.5 ULP, not to the rounded quotient:
                        // hosts may multiply by a rounded reciprocal. The bits are the
                        // reciprocal multiply's, for a report, and the host may give others.
                        (Some(p), Some(q)) if op == OP_F_DIV => {
                            Lane0::new(u64::from((p * (1.0 / q)).to_bits()), true)
                        }
                        (Some(p), Some(q)) => {
                            let out = f32_out(match op {
                                OP_F_ADD => p + q,
                                OP_F_SUB => p - q,
                                _ => p * q,
                            });
                            out.taint(pl.undefined() || ql.undefined())
                        }
                        _ => Lane0::new(0, true),
                    })
                    .collect();
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_IS_NAN | OP_IS_INF => {
                let r = map1(&a[2], &|x| {
                    let f = f32::from_bits(x as u32);
                    Some(u64::from(if op == OP_IS_NAN { f.is_nan() } else { f.is_infinite() }))
                });
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_F_ORD_EQUAL | OP_F_ORD_NOT_EQUAL | OP_F_ORD_LESS_THAN | OP_F_ORD_GREATER_THAN | OP_F_ORD_LESS_THAN_EQUAL
            | OP_F_ORD_GREATER_THAN_EQUAL | OP_F_UNORD_EQUAL | OP_F_UNORD_NOT_EQUAL | OP_F_UNORD_LESS_THAN
            | OP_F_UNORD_GREATER_THAN | OP_F_UNORD_LESS_THAN_EQUAL | OP_F_UNORD_GREATER_THAN_EQUAL => {
                let (x, y) = (v(&a[2]), v(&a[3]));
                let w = rw(ty_of[&a[2]]);
                let r = x
                    .iter()
                    .zip(y)
                    .map(|(&p, &q)| match (float_of(p, w), float_of(q, w)) {
                        (Some(p), Some(q)) => {
                            let unordered = p.is_nan() || q.is_nan();
                            let holds = match op & !1 {
                                OP_F_ORD_EQUAL => p == q,
                                OP_F_ORD_NOT_EQUAL => p != q,
                                OP_F_ORD_LESS_THAN => p < q,
                                OP_F_ORD_GREATER_THAN => p > q,
                                OP_F_ORD_LESS_THAN_EQUAL => p <= q,
                                _ => p >= q,
                            };
                            def(u64::from(if op % 2 == 1 { unordered || holds } else { !unordered && holds }))
                        }
                        _ => Lane0::new(0, true),
                    })
                    .collect();
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            // Operands: flags, T#, S#, ... The descriptors go to `SAMPLE_TAP`; the sample reads zeros.
            OP_EXT_INST if raw_desc == Some(a[2]) && a[3] == RADV_RAW_DESC_SAMPLE => {
                for (k, c) in v(&a[5]).iter().chain(v(&a[6])).enumerate() {
                    assert!(!c.undefined(), "undefined descriptor word {k} in RADV.raw_desc sample");
                    mem.insert(SAMPLE_TAP + 4 * k as u64, c.bits as u32);
                }
                let r = vec![def(0); count(&types, a[0])];
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            // A vector load's V# and offset go to `TYPED_LOAD_TAP`; it reads zeros.
            OP_EXT_INST if raw_desc == Some(a[2]) && a[3] == RADV_RAW_DESC_BUFFER_LOAD && s(&a[4]).bits as u32 & RAW_DESC_FLAG_SCALAR == 0 => {
                for (k, c) in v(&a[5]).iter().chain(v(&a[6])).enumerate() {
                    assert!(!c.undefined(), "undefined descriptor or offset word {k} in RADV.raw_desc load");
                    mem.insert(TYPED_LOAD_TAP + 4 * k as u64, c.bits as u32);
                }
                let r = vec![def(0); count(&types, a[0])];
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_EXT_INST if raw_desc == Some(a[2]) && a[3] == RADV_RAW_DESC_BUFFER_LOAD => {
                assert!(!s(&a[4]).undefined(), "undefined RADV.raw_desc flags");
                let desc = v(&a[5]);
                assert!(desc.iter().all(|c| !c.undefined()), "undefined descriptor in RADV.raw_desc load");
                let w0 = desc[0].bits as u32;
                let w1 = desc[1].bits as u32;
                let num_records = desc[2].bits as u32;
                let w3 = desc[3].bits as u32;
                assert_eq!((w3 >> 28) & 3, 3, "test evaluator: expected raw scalar V# OOB_SELECT 3");
                let base_va = u64::from(w0 & !3) | (u64::from(w1 & 0xFFFF) << 32);
                let voff = s(&a[6]);
                let soff = s(&a[7]);
                let base = s(&a[9]);
                assert!(!voff.undefined() && !soff.undefined() && !base.undefined(), "undefined offset in RADV.raw_desc load");
                let off0 = u64::from((soff.bits as u32).wrapping_add(voff.bits as u32)) + u64::from(base.bits as u32);
                let n = count(&types, a[0]);
                let loaded: Vec<Lane0> = (0..n as u64)
                    .map(|k| {
                        let off = off0 + 4 * k;
                        // As the card bounds a scalar load: NUM_RECORDS bytes, or NUM_RECORDS strides.
                        let stride = u64::from((w1 >> 16) & 0x3FFF);
                        let limit = if stride == 0 { u64::from(num_records) } else { u64::from(num_records) * stride };
                        if off + 4 <= limit {
                            let first = base_va + off;
                            let bits = (0..4u64).fold(0u64, |w, b| w | u64::from(read_byte(mem, first + b)) << (8 * b));
                            let undefined = (0..4u64).any(|b| undefined_bytes.contains(&(first + b)));
                            Lane0::new(bits, undefined)
                        } else {
                            def(0)
                        }
                    })
                    .collect();
                vals.insert(a[1], loaded);
                ty_of.insert(a[1], a[0]);
            }
            OP_EXT_INST => {
                assert_eq!(Some(a[2]), glsl, "only GLSL.std.450 is modelled");
                let args: Vec<&[Lane0]> = a[4..].iter().map(v).collect();
                let w = rw(a[0]);
                let scalar_ty = match types[&a[0]] {
                    Ty::Vector(c, _) => c,
                    _ => a[0],
                };
                let float = matches!(types[&scalar_ty], Ty::Float(_));
                let per = |f: &dyn Fn(&[u64]) -> Option<u64>| -> Vec<Lane0> {
                    (0..args[0].len())
                        .map(|k| {
                            let ops: Vec<Lane0> = args.iter().map(|x| x[k]).collect();
                            let bits: Vec<u64> = ops.iter().map(|c| c.bits).collect();
                            let denormal = float && ops.iter().any(|&c| f32_of(c).is_none());
                            match f(&bits) {
                                Some(r) if !denormal => {
                                    let out = if float { f32_out(f32::from_bits(r as u32)) } else { def(r & mask(w)) };
                                    out.taint(ops.iter().any(|c| c.undefined()))
                                }
                                _ => Lane0::new(0, true),
                            }
                        })
                        .collect()
                };
                let f = |x: u64| f32::from_bits(x as u32);
                let fb = |x: f32| Some(u64::from(x.to_bits()));
                // Min, max and clamp of +0 and -0 may give either.
                let signs_tie = |a: u64, b: u64| f(a) == 0.0 && f(b) == 0.0 && (a ^ b) & 0x8000_0000 != 0;
                let r = match a[3] {
                    GLSL_F_ABS if float && w == 64 => args[0].iter().map(|&c| Lane0 { bits: c.bits & !(1 << 63), ..c }).collect(),
                    GLSL_ROUND_EVEN if float && w == 64 => args[0].iter().map(|&c| Lane0 { bits: f64::from_bits(c.bits).round_ties_even().to_bits(), ..c }).collect(),
                    _ if float && w == 64 => panic!("of f64 GLSL.std.450 arithmetic only FAbs and RoundEven are modelled"),
                    GLSL_U_MIN => per(&|x| Some(x[0].min(x[1]))),
                    GLSL_FIND_U_MSB => {
                        per(&|x| Some((x[0] as u32).checked_ilog2().map_or(u64::MAX, u64::from)))
                    }
                    GLSL_U_MAX => per(&|x| Some(x[0].max(x[1]))),
                    GLSL_S_MIN => per(&|x| Some(sext(x[0], w).min(sext(x[1], w)) as u64)),
                    GLSL_S_MAX => per(&|x| Some(sext(x[0], w).max(sext(x[1], w)) as u64)),
                    GLSL_U_CLAMP => per(&|x| (x[1] <= x[2]).then(|| x[0].max(x[1]).min(x[2]))),
                    GLSL_S_CLAMP => per(&|x| {
                        let (v, lo, hi) = (sext(x[0], w), sext(x[1], w), sext(x[2], w));
                        (lo <= hi).then(|| v.max(lo).min(hi) as u64)
                    }),
                    GLSL_F_ABS => per(&|x| (!f(x[0]).is_nan()).then(|| u64::from(f(x[0]).abs().to_bits()))),
                    GLSL_FLOOR => per(&|x| fb(f(x[0]).floor())),
                    GLSL_CEIL => per(&|x| fb(f(x[0]).ceil())),
                    GLSL_FRACT => per(&|x| fb(f(x[0]) - f(x[0]).floor())),
                    GLSL_TRUNC => per(&|x| fb(f(x[0]).trunc())),
                    GLSL_ROUND_EVEN => per(&|x| fb(f(x[0]).round_ties_even())),
                    GLSL_F_MIN => per(&|x| (!f(x[0]).is_nan() && !f(x[1]).is_nan() && !signs_tie(x[0], x[1])).then(|| u64::from(f(x[0]).min(f(x[1])).to_bits()))),
                    GLSL_F_MAX => per(&|x| (!f(x[0]).is_nan() && !f(x[1]).is_nan() && !signs_tie(x[0], x[1])).then(|| u64::from(f(x[0]).max(f(x[1])).to_bits()))),
                    GLSL_F_CLAMP => per(&|x| {
                        let (v, lo, hi) = (f(x[0]), f(x[1]), f(x[2]));
                        let ties = signs_tie(x[0], x[1]) || signs_tie(u64::from(v.max(lo).to_bits()), x[2]);
                        (![v, lo, hi].iter().any(|g| g.is_nan()) && lo <= hi && !ties).then(|| u64::from(v.max(lo).min(hi).to_bits()))
                    }),
                    GLSL_FMA => per(&|x| fb(f(x[0]).mul_add(f(x[1]), f(x[2])))),
                    // The exponent is an integer, so only the significand is read as a float.
                    GLSL_LDEXP if w == 16 => args[0]
                        .iter()
                        .zip(args[1])
                        .map(|(&x, &n)| {
                            half_to_f32_exact(x.bits as u16)
                                .filter(|_| !x.undefined() && !n.undefined())
                                .and_then(|b| float_to_width(f64::from(f32::from_bits(b)) * 2f64.powi((n.bits as i16).into()), 16, false))
                                .map_or(Lane0::new(0x7e00, true), |b| Lane0::new(b, false))
                        })
                        .collect(),
                    GLSL_LDEXP => {
                        assert_eq!(w, 32, "only f16 and f32 Ldexp are modelled");
                        args[0]
                            .iter()
                            .zip(args[1])
                            .map(|(&x, &n)| match f32_of(x) {
                                Some(xf) if !n.undefined() => {
                                    let exact = f64::from(xf) * 2f64.powi((n.bits as u32 as i32).clamp(-400, 400));
                                    f32_out(exact as f32).taint(x.undefined())
                                }
                                _ => Lane0::new(0, true),
                            })
                            .collect()
                    }
                    // Vulkan bounds `Log2` near 1 by an absolute error alone: the bits are the host's.
                    GLSL_LOG2 => per(&|_| None),
                    // NMin and NMax give the other operand for a NaN; NClamp is NMax then NMin.
                    GLSL_N_MIN => per(&|x| (!signs_tie(x[0], x[1])).then(|| u64::from(f(x[0]).min(f(x[1])).to_bits()))),
                    GLSL_N_MAX => per(&|x| (!signs_tie(x[0], x[1])).then(|| u64::from(f(x[0]).max(f(x[1])).to_bits()))),
                    GLSL_N_CLAMP => per(&|x| {
                        let low = f(x[0]).max(f(x[1]));
                        let ties = signs_tie(x[0], x[1]) || signs_tie(u64::from(low.to_bits()), x[2]);
                        (f(x[1]) <= f(x[2]) && !ties).then(|| u64::from(low.min(f(x[2])).to_bits()))
                    }),
                    GLSL_UNPACK_HALF_2X16 => {
                        let c = args[0][0];
                        [c.bits as u16, (c.bits >> 16) as u16]
                            .into_iter()
                            .map(|h| match half_to_f32_exact(h) {
                                Some(bits) => Lane0::new(u64::from(bits), c.undefined()),
                                None => Lane0::new(0, true),
                            })
                            .collect()
                    }
                    // Toward zero, not to nearest even: GLSL leaves the
                    // rounding to the driver, and the translation's typed half stores count on
                    // RADV's v_cvt_pkrtz_f16_f32 (`Target::rounds_halves_toward_zero`, the default).
                    GLSL_PACK_HALF_2X16 => {
                        let halves: Vec<Option<u16>> = args[0].iter().map(|&c| if c.undefined() { None } else { f32_to_half_rtz(c.bits as u32) }).collect();
                        match (halves[0], halves[1]) {
                            (Some(x), Some(y)) => vec![def(u64::from(x) | u64::from(y) << 16)],
                            _ => vec![Lane0::new(0, true)],
                        }
                    }
                    // round(clamp(x, -1, 1) * 32767) in each half. GLSL leaves the way a tie rounds
                    // to the host.
                    GLSL_PACK_SNORM_2X16 => {
                        let snorm = |c: Lane0| {
                            let x = f32_of(c).filter(|x| !x.is_nan())?;
                            let scaled = x.clamp(-1.0, 1.0) * 32767.0;
                            (scaled.fract().abs() != 0.5).then(|| scaled.round() as i16 as u16)
                        };
                        match (snorm(args[0][0]), snorm(args[0][1])) {
                            (Some(x), Some(y)) => vec![def(u64::from(x) | u64::from(y) << 16)],
                            _ => vec![Lane0::new(0, true)],
                        }
                    }
                    other => panic!("unhandled GLSL.std.450 instruction {other} in test evaluator"),
                };
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_GROUP_NON_UNIFORM_BALLOT => {
                // Every lane agrees with lane 0: a true predicate sets the bits of 64 lanes, as many
                // as a wave64 module reads (a wave32 module reads the first word alone).
                let p = s(&a[3]);
                let word = Lane0::new(if p.bits != 0 { u64::from(u32::MAX) } else { 0 }, p.undefined());
                vals.insert(a[1], vec![word, word, def(0), def(0)]);
                ty_of.insert(a[1], a[0]);
            }
            OP_GROUP_NON_UNIFORM_INVERSE_BALLOT => {
                let m = v(&a[3])[0];
                vals.insert(a[1], vec![Lane0 { bits: m.bits & 1, ..m }]);
                ty_of.insert(a[1], a[0]);
            }
            OP_GROUP_NON_UNIFORM_ELECT => {
                vals.insert(a[1], vec![def(1)]);
                ty_of.insert(a[1], a[0]);
            }
            // One invocation: the exchange always sees what it loads.
            OP_ATOMIC_COMPARE_EXCHANGE => {
                let ptr = ptrs[&a[2]];
                let old = match ptr {
                    Ptr::Local { var, at, .. } => locals[&var][at],
                    Ptr::Phys { addr, .. } => Lane0::new(u64::from(mem[&addr]), false),
                    _ => panic!("compare-exchange on {ptr:?}"),
                };
                let (value, comparator) = (s(&a[6]), s(&a[7]));
                assert!(!old.undefined() && !comparator.undefined(), "compare-exchange on undefined bits");
                if old.bits == comparator.bits {
                    match ptr {
                        Ptr::Local { var, at, .. } => locals.get_mut(&var).unwrap()[at] = value,
                        Ptr::Phys { addr, .. } => drop(mem.insert(addr, value.bits as u32)),
                        _ => unreachable!(),
                    }
                }
                vals.insert(a[1], vec![old]);
                ty_of.insert(a[1], a[0]);
            }
            OP_ATOMIC_I_ADD => {
                let Ptr::Phys { addr, .. } = ptrs[&a[2]] else { panic!("atomic add on a pointer to no memory") };
                let old = mem[&addr];
                mem.insert(addr, old.wrapping_add(s(&a[5]).bits as u32));
                vals.insert(a[1], vec![Lane0::new(u64::from(old), false)]);
                ty_of.insert(a[1], a[0]);
            }
            OP_GROUP_NON_UNIFORM_BROADCAST_FIRST => {
                let r = v(&a[3]).to_vec();
                vals.insert(a[1], r);
                ty_of.insert(a[1], a[0]);
            }
            OP_PHI => {
                let picked = a[2..].as_chunks::<2>().0.iter().find(|pair| pair[1] == prev_label).map(|pair| v(&pair[0]).to_vec());
                vals.insert(a[1], picked.expect("matching phi predecessor"));
                ty_of.insert(a[1], a[0]);
            }
            OP_BRANCH => {
                prev_label = cur_label;
                pc = labels[&a[0]];
            }
            OP_BRANCH_CONDITIONAL => {
                let cond = s(&a[0]);
                assert!(!cond.undefined(), "branch on an undefined condition");
                let target = if cond.bits != 0 { a[1] } else { a[2] };
                prev_label = cur_label;
                pc = labels[&target];
            }
            OP_SWITCH => {
                let sel = s(&a[0]);
                assert!(!sel.undefined(), "switch on an undefined selector");
                let target = a[2..].as_chunks::<2>().0.iter().find(|pair| u64::from(pair[0]) == sel.bits).map_or(a[1], |pair| pair[1]);
                prev_label = cur_label;
                pc = labels[&target];
            }
            OP_RETURN => break,
            OP_FUNCTION_CALL => {
                let callee = functions[&a[2]];
                let args: Vec<Vec<Lane0>> = a[3..].iter().map(|id| v(id).to_vec()).collect();
                let mut at = callee + 1;
                for arg in args {
                    let (param, pa) = body[at];
                    assert_eq!(param, OP_FUNCTION_PARAMETER);
                    vals.insert(pa[1], arg);
                    ty_of.insert(pa[1], pa[0]);
                    at += 1;
                }
                calls.push((pc, a[1], cur_label, prev_label));
                ty_of.insert(a[1], a[0]);
                pc = at;
            }
            OP_RETURN_VALUE => {
                let r = v(&a[0]).to_vec();
                let (back, result, label, prev) = calls.pop().expect("a return from a called function");
                vals.insert(result, r);
                (pc, cur_label, prev_label) = (back, label, prev);
            }
            OP_FUNCTION | OP_FUNCTION_PARAMETER | OP_FUNCTION_END => {}
            other => panic!("unhandled SPIR-V opcode {other} in test evaluator"),
        }
    }
    undefined_bytes
}

fn double_arithmetic(op: u32, p: f64, q: f64, toward_zero: bool) -> f64 {
    let near = match op {
        OP_F_ADD => p + q,
        OP_F_SUB => p - q,
        _ => p * q,
    };
    if !toward_zero || near == 0.0 || near.is_nan() {
        return near;
    }
    if near.is_infinite() {
        return if p.is_finite() && q.is_finite() { f64::MAX.copysign(near) } else { near };
    }
    let rest = if op == OP_F_MUL {
        p.mul_add(q, -near)
    } else {
        let q = if op == OP_F_SUB { -q } else { q };
        let t = near - p;
        (p - (near - t)) + (q - t)
    };
    if rest != 0.0 && (rest < 0.0) != (near < 0.0) { f64::from_bits(near.to_bits() - 1) } else { near }
}

/// The double `x` as a float `width` bits wide, rounded to nearest even or toward zero, in bits;
/// `None` for a NaN, whose payload the host picks, or a single or double denormal, which the host
/// may flush. Half denormals stay, as in `half_to_f32_exact`.
fn float_to_width(x: f64, width: u32, toward_zero: bool) -> Option<u64> {
    if x.is_nan() {
        return None;
    }
    match width {
        64 => {
            let bits = x.to_bits();
            (bits & 0x7ff0_0000_0000_0000 != 0 || bits << 1 == 0).then_some(bits)
        }
        32 => {
            let mut r = x as f32;
            if toward_zero && f64::from(r).abs() > x.abs() {
                r = f32::from_bits(r.to_bits() - 1);
            }
            let bits = r.to_bits();
            (bits & 0x7f80_0000 != 0 || bits << 1 == 0).then_some(u64::from(bits))
        }
        16 => {
            let sign = if x.is_sign_negative() { 0x8000 } else { 0 };
            let a = x.abs();
            if a.is_infinite() {
                return Some(sign | 0x7c00);
            }
            // In units of the half's last place: 2^-24 below the normals, 2^(e - 10) in [2^e, 2^(e + 1)).
            let e = ((a.to_bits() >> 52) as i32 - 1023).max(-14);
            let units = a * 2f64.powi(10 - e);
            let units = if toward_zero { units.trunc() } else { units.round_ties_even() };
            let bits = ((e + 15) as u64) * 1024 + units as u64 - 1024;
            Some(sign | if bits < 0x7c00 { bits } else if toward_zero { 0x7bff } else { 0x7c00 })
        }
        _ => panic!("no {width}-bit float"),
    }
}

fn half_to_f32_exact(h: u16) -> Option<u32> {
    let sign = u32::from(h & 0x8000) << 16;
    let (e, m) = (u32::from(h >> 10 & 0x1f), u32::from(h & 0x3ff));
    match e {
        0x1f if m != 0 => None,
        0x1f => Some(sign | 0x7f80_0000),
        0 => Some(sign | (m as f32 * 2f32.powi(-24)).to_bits()),
        _ => Some(sign | (e + 112) << 23 | m << 13),
    }
}

/// An f32 narrowed to a half toward zero, as the AMD host's `packHalf2x16` (`v_cvt_pkrtz_f16_f32`)
/// does, which `Target::rounds_halves_toward_zero` (the default) assumes. A finite value
/// past the largest half gives the largest half; `None` for a NaN, which that host may quiet.
fn f32_to_half_rtz(bits: u32) -> Option<u16> {
    let sign = (bits >> 16) as u16 & 0x8000;
    let abs = bits & 0x7fff_ffff;
    if abs > 0x7f80_0000 {
        return None;
    }
    if abs == 0x7f80_0000 {
        return Some(sign | 0x7c00);
    }
    if abs >> 23 == 0 {
        return Some(sign);
    }
    let e = (abs >> 23) as i32 - 127;
    let m = abs & 0x7f_ffff | 0x80_0000;
    Some(sign | match e {
        16.. => 0x7bff,
        -14..=15 => ((e + 15) as u16) << 10 | ((m & 0x7f_ffff) >> 13) as u16,
        _ => {
            let shift = (-e - 1) as u32;
            if shift >= 32 { 0 } else { (m >> shift) as u16 }
        }
    })
}

struct Bytes<'a>(u64, &'a [u8]);

impl crate::gfx10::exec::Host for Bytes<'_> {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        let Some(offset) = addr.checked_sub(self.0) else { return false };
        let Some(bytes) = self.1.get(offset as usize..).and_then(|b| b.get(..out.len())) else {
            return false;
        };
        out.copy_from_slice(bytes);
        true
    }
}

#[test]
fn mubuf_mode0_bounds_exclude_soffset() {
    use crate::gfx10::exec::{EXEC, Machine, Program, Wave};

    const BASE: u64 = 0x1000_0000;
    const OUT: u64 = 0x2000_0000;

    struct Case {
        label: &'static str,
        oob: u32,
        stride: u32,
        records: u32,
        soffset: u32,
        idxen: bool,
        offen: bool,
        vindex: u32,
        voffset: u32,
        offset: u16,
        expected: [u32; 2],
    }

    // Native GFX1036 measurements for raw buffer_load_dwordx2.
    let cases = [
        Case { label: "row1 mode0 imm 0", oob: 0, stride: 16, records: 4, soffset: 32, idxen: false, offen: false, vindex: 0, voffset: 0, offset: 0, expected: [0x5eed_0020, 0x5eed_0024] },
        Case { label: "row2 mode0 imm 12", oob: 0, stride: 16, records: 4, soffset: 32, idxen: false, offen: false, vindex: 0, voffset: 0, offset: 12, expected: [0x5eed_002c, 0x0000_0000] },
        Case { label: "row3 mode0 imm 16", oob: 0, stride: 16, records: 4, soffset: 32, idxen: false, offen: false, vindex: 0, voffset: 0, offset: 16, expected: [0x0000_0000, 0x0000_0000] },
        Case { label: "row4 mode0 voffset 12", oob: 0, stride: 16, records: 4, soffset: 32, idxen: false, offen: true, vindex: 0, voffset: 12, offset: 0, expected: [0x5eed_002c, 0x0000_0000] },
        Case { label: "row5 mode0 voffset 12 index 1", oob: 0, stride: 16, records: 4, soffset: 32, idxen: true, offen: true, vindex: 1, voffset: 12, offset: 0, expected: [0x5eed_003c, 0x0000_0000] },
        Case { label: "row6a mode0 voffset 12 index 4", oob: 0, stride: 16, records: 4, soffset: 32, idxen: true, offen: true, vindex: 4, voffset: 12, offset: 0, expected: [0x0000_0000, 0x0000_0000] },
        Case { label: "row6b mode0 zero records no index", oob: 0, stride: 16, records: 0, soffset: 32, idxen: false, offen: true, vindex: 0, voffset: 12, offset: 0, expected: [0x0000_0000, 0x0000_0000] },
        Case { label: "row7 mode3 extent 36 imm 0", oob: 3, stride: 0, records: 36, soffset: 32, idxen: false, offen: false, vindex: 0, voffset: 0, offset: 0, expected: [0x5eed_0020, 0x0000_0000] },
        // Not measured on the card: keeps this path consistent with the interpreter when the
        // mode-0 offset wraps. How the card bounds a wrapped dword is open.
        Case { label: "offline mode0 voffset wraps", oob: 0, stride: 16, records: 4, soffset: 4, idxen: false, offen: true, vindex: 0, voffset: 0xffff_fffc, offset: 0, expected: [0x0000_0000, 0x0000_0000] },
    ];

    let data: Vec<_> = (0..256u32).step_by(4).map(|off| 0x5eed_0000 | off).collect();
    let bytes = words_to_bytes(&data);
    for wave64 in [false, true] {
        for case in &cases {
            let w1_desc = ((BASE >> 32) as u32 & 0xFFFF) | ((case.stride & 0x3FFF) << 16);
            let load_w0 = 0xE034_0000
                | (u32::from(case.idxen) << 13)
                | (u32::from(case.offen) << 12)
                | u32::from(case.offset & 0x0FFF);
            let load_w1 = (10u32 << 24) | (1u32 << 16) | (4u32 << 8) | 2u32;

            let mut insns = vec![
                assemble("s_mov_b32", Some(Arg::S(4)), &[Arg::Lit(BASE as u32)], Mods::default()).unwrap(),
                assemble("s_mov_b32", Some(Arg::S(5)), &[Arg::Lit(w1_desc)], Mods::default()).unwrap(),
                assemble("s_mov_b32", Some(Arg::S(6)), &[Arg::Lit(case.records)], Mods::default()).unwrap(),
                assemble("s_mov_b32", Some(Arg::S(7)), &[Arg::Lit(case.oob << 28)], Mods::default()).unwrap(),
                assemble("s_mov_b32", Some(Arg::S(10)), &[Arg::Lit(case.soffset)], Mods::default()).unwrap(),
                assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0xdead_beef)], Mods::default()).unwrap(),
                assemble("v_mov_b32", Some(Arg::V(5)), &[Arg::Lit(0xdead_beef)], Mods::default()).unwrap(),
            ];
            match (case.idxen, case.offen) {
                (true, true) => {
                    insns.push(assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(case.vindex)], Mods::default()).unwrap());
                    insns.push(assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit(case.voffset)], Mods::default()).unwrap());
                }
                (true, false) => {
                    insns.push(assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(case.vindex)], Mods::default()).unwrap());
                }
                (false, true) => {
                    insns.push(assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(case.voffset)], Mods::default()).unwrap());
                }
                (false, false) => {}
            }
            insns.push(vec![load_w0, load_w1]);
            let gfx = Program::new(&program(&insns), wave64).unwrap();
            assert_eq!(gfx.insts[gfx.insts.len() - 2].name(), Some("buffer_load_dwordx2"));
            let mut wave = Wave::new(0);
            wave.s[usize::from(EXEC)] = u32::MAX;
            wave.s[usize::from(EXEC) + 1] = if wave64 { u32::MAX } else { 0 };
            let mut host = Bytes(BASE, &bytes);
            let mut cpu = Machine::new(&gfx, wave, &mut host);
            cpu.run().unwrap();
            let loaded = [cpu.wave.v[4][0], cpu.wave.v[5][0]];
            assert_eq!(loaded, case.expected, "GFX10 {}, wave64={wave64}", case.label);

            insns.push(assemble("v_mov_b32", Some(Arg::V(0)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap());
            insns.push(assemble("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap());
            insns.push(vec![0xDC70_8000, 0x007D_0400]); // global_store_dword v[0:1], v4, off
            insns.push(vec![0xDC70_8004, 0x007D_0500]); // global_store_dword v[0:1], v5, off offset:4

            let code = program(&insns);
            let opts = ShaderOptions {
                stage: ShaderStage::Compute,
                wave64,
                workgroup_size: [if wave64 { 64 } else { 32 }, 1, 1],
                full_buffers: true,
                ..ShaderOptions::default()
            };
            let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
            assert_spirv_valid(&compiled.as_bytes());

            let mut mem: HashMap<_, _> = data.iter().enumerate()
                .map(|(i, &value)| (BASE + i as u64 * 4, value))
                .collect();
            mem.insert(OUT, 0xdead_beef);
            mem.insert(OUT + 4, 0xdead_beef);
            eval_spirv_lane0(&compiled.words, &mut mem);
            let got = [mem[&OUT], mem[&(OUT + 4)]];
            assert_eq!(got, case.expected, "SPIR-V {}, wave64={wave64}", case.label);
        }
    }
}

#[test]
fn lane_and_relative_writes_of_a_shared_vgpr_reach_its_row() {
    use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
    use Arg::{Lit, S, V};
    struct Nothing;
    impl Host for Nothing {
        fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
            false
        }
    }
    const OUT: u64 = 0x2000_0000;
    // Wave64 with 32 VGPRs in the header: v32 and v33 are shared registers.
    let body = [
        assemble("s_mov_b32", Some(S(0)), &[Lit(0x1234)], Mods::default()).unwrap(),
        assemble("v_writelane_b32", Some(V(32)), &[S(0), Lit(0)], Mods::default()).unwrap(),
        assemble("s_mov_b32", Some(S(124)), &[Lit(1)], Mods::default()).unwrap(),
        assemble("v_mov_b32", Some(V(1)), &[Lit(0x55)], Mods::default()).unwrap(),
        assemble("v_movreld_b32", Some(V(32)), &[V(1)], Mods::default()).unwrap(), // v33
        assemble("v_movrels_b32", Some(V(2)), &[V(32)], Mods::default()).unwrap(), // v33
        assemble("v_mov_b32", Some(V(3)), &[V(33)], Mods::default()).unwrap(),
        assemble("v_mov_b32", Some(V(4)), &[V(32)], Mods::default()).unwrap(),
    ];

    let program_ = Program::new(&program(&body), true).unwrap().with_vgprs(32);
    let mut wave = Wave::new(0);
    wave.s[usize::from(EXEC)] = u32::MAX;
    wave.s[usize::from(EXEC) + 1] = u32::MAX;
    let mut host = Nothing;
    let mut machine = Machine::new(&program_, wave, &mut host);
    machine.run().unwrap();
    let expected = [machine.wave.v[4][0], machine.wave.v[2][0], machine.wave.v[3][0]];
    assert_eq!(expected, [0x1234, 0x55, 0x55], "the interpreter's lane 0");

    let mut insns = body.to_vec();
    insns.push(assemble("v_mov_b32", Some(V(5)), &[Lit(OUT as u32)], Mods::default()).unwrap());
    insns.push(assemble("v_mov_b32", Some(V(6)), &[Lit((OUT >> 32) as u32)], Mods::default()).unwrap());
    insns.push(vec![0xDC70_8000, 0x007D_0405]); // global_store_dword v[5:6], v4, off
    insns.push(vec![0xDC70_8004, 0x007D_0205]); // global_store_dword v[5:6], v2, off offset:4
    insns.push(vec![0xDC70_8008, 0x007D_0305]); // global_store_dword v[5:6], v3, off offset:8
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        vgprs: 32,
        workgroup_size: [64, 1, 1],
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&program(&insns), &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let mut mem: HashMap<u64, u32> = (0..3).map(|k| (OUT + 4 * k, 0xdead_beef)).collect();
    eval_spirv_lane0(&compiled.words, &mut mem);
    let got = [mem[&OUT], mem[&(OUT + 4)], mem[&(OUT + 8)]];
    assert_eq!(got, expected, "v32 after v_writelane_b32, v33 by v_movrels_b32 and by name, after v_movreld_b32");
}

#[test]
fn floor_and_round_conversions_agree_with_the_interpreter() {
    use crate::harness::instructions::{Reference, Runs, Start};
    const OUT: u64 = 0x2000_0000;

    let inputs: &[u32] = &[
        // RX 6750 XT words, through the interpreter's tests: rpi of 8588465.0 and -8460305.0 is
        // the integer itself; both conversions take a NaN to the end of its sign.
        0x4b03_0cb1, 0xcb01_1811, 0x7fc0_0000, 0xffc1_2345,
        0x7f80_0001, 0xff80_0001, 0x7f80_0000, 0xff80_0000, 0x7f7f_ffff, 0xff7f_ffff,
        // 2^31 - 2^7, 2^31, 2^31 + 2^8, and their negatives.
        0x4eff_ffff, 0x4f00_0000, 0x4f00_0001, 0xceff_ffff, 0xcf00_0000, 0xcf00_0001,
        0x0000_0001, 0x8000_0001, 0x007f_ffff, 0x807f_ffff, 0x0000_0000, 0x8000_0000,
        // x + 0.5 not exact in single precision: 8388609.0, 0.49999997, and their negatives.
        0x4b00_0001, 0xcb00_0001, 0x3eff_ffff, 0xbeff_ffff,
        // 8388607.5, 16777215.0, -2^-30, -0.50000006, 1.9999999, and their mirror images.
        0x4aff_ffff, 0xcaff_ffff, 0x4b7f_ffff, 0xcb7f_ffff, 0xb080_0000, 0x3080_0000,
        0xbf00_0001, 0x3f00_0001, 0x3fff_ffff, 0xbfff_ffff,
        0x3f00_0000, 0xbf00_0000, 0x3fc0_0000, 0xbfc0_0000, 0x4020_0000, 0xc020_0000,
        0x3f80_0000, 0xbf80_0000,
    ];
    let forms = [
        ("v_cvt_rpi_i32_f32", Mods::default()),
        ("v_cvt_flr_i32_f32", Mods::default()),
        ("v_cvt_rpi_i32_f32", Mods { neg: 1, ..Mods::default() }),
        ("v_cvt_flr_i32_f32", Mods { neg: 1, ..Mods::default() }),
        ("v_cvt_rpi_i32_f32", Mods { abs: 1, ..Mods::default() }),
        ("v_cvt_flr_i32_f32", Mods { abs: 1, ..Mods::default() }),
    ];

    for (name, mods) in forms {
        let convert = assemble(name, Some(Arg::V(0)), &[Arg::V(1)], mods).unwrap();
        let mut lanes = [0; 64];
        lanes[..inputs.len()].copy_from_slice(inputs);
        let start = Start { v: vec![(1, lanes)], ..Start::default() };
        let expected = Reference.run(&program(std::slice::from_ref(&convert)), &start).unwrap().v[0];

        for (lane, &x) in inputs.iter().enumerate() {
            let code = program(&[
                assemble("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit(x)], Mods::default()).unwrap(),
                convert.clone(),
                assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap(),
                assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap(),
                vec![0xDC70_8000, 0x007D_0002], // global_store_dword v[2:3], v0, off
            ]);
            let opts = ShaderOptions { stage: ShaderStage::Compute, wave64: true, workgroup_size: [64, 1, 1], ..ShaderOptions::default() };
            let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
            if lane == 0 {
                assert_spirv_valid(&compiled.as_bytes());
            }
            let mut mem = HashMap::from([(OUT, 0xdead_beef)]);
            eval_spirv_lane0(&compiled.words, &mut mem);
            let (got, want) = (mem[&OUT], expected[lane]);
            assert!(got == want, "{name} (neg {}, abs {}) of {x:#010x}: translated {got:#010x}, interpreter {want:#010x}", mods.neg, mods.abs);
        }
    }
}

/// `d16_hi_x` is held to the interpreter's half, but in the high half with the low half kept, as
/// RDNA2 does it (`d16_hi_x_loads_keep_the_low_half_as_rdna2`): the interpreter writes the low half.
#[test]
fn d16_formatted_loads_narrow_as_the_interpreter() {
    // Every numeric type, and every element layout once.
    d16_loads_narrow(&[1, 2, 3, 4, 5, 6, 13, 22, 29, 36, 38, 45, 50, 61, 64, 71, 74, 77], 2_000);
}

fn d16_loads_narrow(formats: &[u32], at_least: usize) {
    use crate::gfx10::exec::{APPROX, EXEC, Machine, OPAQUE, Program, Wave};

    const BASE: u64 = 0x1000_0000;
    const OUT: u64 = 0x2000_0000;
    let values: [u32; 52] = [
        // Measured on GFX1036: 32_FLOAT, 16_FLOAT, 16_USCALED, 32_UINT, 32_SINT.
        0x7c00_fc00, 0x477f_ff00, 0xfdfb, 0xfdff, 0xffff, 0x0001_0000, 0x0000_8000, 0x7fff, 0x477f,
        0x7f80_0001, 0xff80_0001, 0x7fa0_0000, 0xffbf_e000, 0x7fc0_0000, 0xffc0_0001, 0x7c01, 0xfc01, 0x7e00, 0xfe00, 0x7d55,
        0x7f80_0000, 0xff80_0000, 0x7c00, 0xfc00,
        0x477f_e000, 0x477f_e100, 0x477f_efff, 0x477f_f000, 0x4780_0000, 0xc77f_f000,
        0x3380_0000, 0x3340_0000, 0x3800_0000, 0x387f_e000, 0x0001, 0x03ff, 0x8001, 0x0000_0001, 0x807f_ffff,
        0x3f80_3000, 0x3eaa_aaab, 0xbf9f_ffff, 0x4049_0fdb,
        0x8000, 0xffff_ffff, 0x8000_0000, 0xffff_8000, 0xffff_7fff, 0x0001_7fff, 0x7fff_ffff, 0x0000_0000, 0x3c00,
    ];
    // MUBUF by index through s[4:7] into v[4:7]; opcode bit 7 is the first word's bit 25. MTBUF's
    // opcode bit 3 is the second word's bit 21, its format the first word's bits 19-25.
    let mubuf = |op: u32| vec![0xe000_2000 | (op & 0x7f) << 18 | (op >> 7) << 25, 0x8001_0400];
    let mtbuf = |op: u32, format: u32| vec![0xe800_2000 | (op & 7) << 16 | format << 19, 0x8001_0400 | (op >> 3) << 21];
    let loads: [(&str, u32, usize); 9] = [
        ("buffer_load_format_d16_x", 0x80, 1),
        ("buffer_load_format_d16_xy", 0x81, 2),
        ("buffer_load_format_d16_xyz", 0x82, 3),
        ("buffer_load_format_d16_xyzw", 0x83, 4),
        ("buffer_load_format_d16_hi_x", 0x26, 1),
        ("tbuffer_load_format_d16_x", 8, 1),
        ("tbuffer_load_format_d16_xy", 9, 2),
        ("tbuffer_load_format_d16_xyz", 10, 3),
        ("tbuffer_load_format_d16_xyzw", 11, 4),
    ];
    let held = |r: usize| 0xbeef_0000 | (0x1111 * (r as u32 + 1));
    let mut compared = 0;
    for &format in formats {
        let entry = super::mem::gfx10_format_entry(format);
        let widths: [u32; 4] = std::array::from_fn(|c| entry >> (6 * c) & 63);
        let bytes = widths.iter().sum::<u32>() / 8;
        for (records, swizzle) in [(1u32, [4u32, 5, 6, 7]), (0, [4, 5, 6, 1])] {
            let dst_sel = swizzle.iter().enumerate().fold(0, |bits, (c, s)| bits | s << (3 * c));
            let vsharp = [BASE as u32, (BASE >> 32) as u32 | bytes << 16, records, dst_sel | format << 12 | 1 << 24];
            for (name, op, n) in loads {
                let load = if name.starts_with('t') { mtbuf(op, format) } else { mubuf(op) };
                let p = Program::new(&program(std::slice::from_ref(&load)), false).unwrap();
                assert_eq!(p.insts[0].name(), Some(name));
                let mut insns = vec![];
                for (r, w) in vsharp.iter().enumerate() {
                    insns.push(assemble("s_mov_b32", Some(Arg::S(4 + r as u8)), &[Arg::Lit(*w)], Mods::default()).unwrap());
                }
                insns.push(assemble("v_mov_b32", Some(Arg::V(0)), &[Arg::Lit(0)], Mods::default()).unwrap());
                for r in 0..4 {
                    insns.push(assemble("v_mov_b32", Some(Arg::V(4 + r as u8)), &[Arg::Lit(held(r))], Mods::default()).unwrap());
                }
                insns.push(assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap());
                insns.push(assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap());
                insns.push(load);
                for r in 0..2u32 {
                    // global_store_dword v[2:3], v(4 + r), off offset:4r
                    insns.push(vec![0xDC70_8000 | (4 * r), 0x007D_0402 | (r << 8)]);
                }
                let opts = ShaderOptions { stage: ShaderStage::Compute, workgroup_size: [32, 1, 1], full_buffers: true, ..ShaderOptions::default() };
                let compiled = translate_gfx10_to_spirv(&program(&insns), &opts).unwrap();
                // Out of range the element is not read, and UNORM and SNORM channels the interpreter
                // marks APPROX: one row will do. Rows a narrow format makes alike run once.
                let rows = if records == 0 || matches!(entry >> 24 & 7, 0 | 1) { 1 } else { values.len() };
                let mut seen = BTreeSet::new();
                for row in 0..rows {
                    let channel = |c: usize| values[(row + c) % values.len()];
                    let mut element = 0u128;
                    let mut bit = 0;
                    for (c, &w) in widths.iter().enumerate() {
                        element |= u128::from(channel(c) & if w >= 32 { u32::MAX } else { (1 << w) - 1 }) << bit;
                        bit += w;
                    }
                    if !seen.insert(element) {
                        continue;
                    }
                    let memory = element.to_le_bytes();
                    let mut mem = HashMap::with_capacity(10);
                    for k in 0..8 {
                        mem.insert(BASE + 4 * k, (element.checked_shr(32 * k as u32).unwrap_or(0)) as u32);
                    }
                    eval_spirv_lane0(&compiled.words, &mut mem);

                    let mut wave = Wave::new(0);
                    wave.s[usize::from(EXEC)] = 1;
                    wave.s[4..8].copy_from_slice(&vsharp);
                    for r in 0..4 {
                        wave.v[4 + r][0] = held(r);
                    }
                    let mut host = Bytes(BASE, &memory[..bytes as usize]);
                    let mut cpu = Machine::new(&p, wave, &mut host);
                    cpu.run().unwrap_or_else(|e| panic!("format {format} {name}: interpreter: {e}"));
                    for r in 0..n.div_ceil(2) {
                        if cpu.wave.vt[4 + r][0] & (APPROX | OPAQUE) != 0 {
                            continue;
                        }
                        compared += 1;
                        let (got, want) = (mem[&(OUT + 4 * r as u64)], cpu.wave.v[4 + r][0]);
                        assert_eq!(
                            got, want,
                            "format {format} {name} records {records} v{}, channels {:08x} {:08x}",
                            4 + r, channel(2 * r), channel(2 * r + 1)
                        );
                    }
                }
            }
        }
    }
    assert!(compared > at_least, "only {compared} registers compared");
}

/// `buffer_load_format_d16_hi_x` on RDNA2 (GFX1036, wave32 and wave64 alike): the half goes
/// to the destination's high half, narrowed as the other `d16` loads, and its low half (seeded
/// 0x1234) is kept. The full translation and the interpreter give these words.
#[test]
fn d16_hi_x_loads_keep_the_low_half_as_rdna2() {
    use crate::gfx10::exec::{EXEC, Machine, Program, Wave};

    const BASE: u64 = 0x1000_0000;
    const OUT: u64 = 0x2000_0000;
    for (format, element, card) in [(13u32, 0xfdfb_u32, 0xfdfb_1234_u32), (22, 0x477f_ff00, 0x7bff_1234), (20, 0x0001_0000, 0xffff_1234)] {
        let bytes = if format == 13 { 2 } else { 4 };
        let vsharp = [BASE as u32, (BASE >> 32) as u32 | bytes << 16, 1, 0xfac | format << 12 | 1 << 24];
        // buffer_load_format_d16_hi_x v4, v0, s[4:7], 0 idxen
        let load = vec![0xe000_2000 | (0x26 << 18), 0x8001_0400];
        let mut insns = vec![];
        for (r, w) in vsharp.iter().enumerate() {
            insns.push(assemble("s_mov_b32", Some(Arg::S(4 + r as u8)), &[Arg::Lit(*w)], Mods::default()).unwrap());
        }
        insns.push(assemble("v_mov_b32", Some(Arg::V(0)), &[Arg::Lit(0)], Mods::default()).unwrap());
        insns.push(assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0xbeef_1234)], Mods::default()).unwrap());
        insns.push(assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap());
        insns.push(assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap());
        insns.push(load.clone());
        insns.push(vec![0xDC70_8000, 0x007D_0402]); // global_store_dword v[2:3], v4, off
        let opts = ShaderOptions { stage: ShaderStage::Compute, workgroup_size: [32, 1, 1], full_buffers: true, ..ShaderOptions::default() };
        let compiled = translate_gfx10_to_spirv(&program(&insns), &opts).unwrap();
        let mut mem = HashMap::from([(BASE, element), (BASE + 4, 0)]);
        eval_spirv_lane0(&compiled.words, &mut mem);
        assert_eq!(mem[&OUT], card, "format {format} element {element:08x}: translated {:08x}, RDNA2 {card:08x}", mem[&OUT]);

        let p = Program::new(&program(&[load]), false).unwrap();
        assert_eq!(p.insts[0].name(), Some("buffer_load_format_d16_hi_x"));
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = u32::MAX;
        wave.s[4..8].copy_from_slice(&vsharp);
        wave.v[4][0] = 0xbeef_1234;
        let data = element.to_le_bytes();
        let mut host = Bytes(BASE, &data[..bytes as usize]);
        let mut cpu = Machine::new(&p, wave, &mut host);
        cpu.run().unwrap();
        assert_eq!(cpu.wave.v[4][0], card, "format {format}: the interpreter's word");
    }
}

#[test]
fn spilled_lanes_stay_in_their_vector_register_where_every_lane_is_on_the_host() {
    use Arg::{Code, S, V};
    let op = |name, dst, src: &[Arg]| assemble(name, dst, src, Mods::default()).unwrap();
    let spills = |lanes: u16| {
        let mut ops = Vec::new();
        for k in 0..lanes {
            ops.push(op("s_add_u32", Some(S(1)), &[S(0), Code(128 + k)]));
            ops.push(op("v_writelane_b32", Some(V(2)), &[S(1), Code(128 + k)]));
        }
        for k in 0..lanes {
            ops.push(op("v_readlane_b32", Some(S(2)), &[V(2), Code(128 + k)]));
            ops.push(op("s_add_u32", Some(S(3)), &[S(3), S(2)]));
        }
        program(&ops)
    };
    let count = |w: &[u32], op: u32| spirv_insts(w).iter().filter(|(o, _)| *o == op).count();
    // A mesh group of whole waves has every lane on the host as a compute group does; one of 48
    // threads leaves its second wave32 partly empty.
    let cases = [(ShaderStage::Compute, 32, true), (ShaderStage::Mesh, 64, true), (ShaderStage::Mesh, 48, false), (ShaderStage::Pixel, 32, false)];
    for (stage, threads, in_register) in cases {
        let opts = ShaderOptions { stage, workgroup_size: [threads, 1, 1], ..ShaderOptions::default() };
        let [few, many] = [4, 24].map(|lanes| translate_gfx10_to_spirv(&spills(lanes), &opts).unwrap().words);
        if in_register {
            assert_eq!(count(&few, OP_GROUP_NON_UNIFORM_SHUFFLE), 4);
            assert_eq!(count(&many, OP_GROUP_NON_UNIFORM_SHUFFLE), 24);
            assert_eq!(count(&few, OP_VARIABLE), count(&many, OP_VARIABLE), "no variable a lane");
        } else {
            assert_eq!(count(&many, OP_GROUP_NON_UNIFORM_SHUFFLE), 0);
            assert_eq!(count(&many, OP_VARIABLE), count(&few, OP_VARIABLE) + 20, "a variable a lane");
        }
        let valid = translate_gfx10_to_spirv(&spills(24), &ShaderOptions { strip_custom_ext_for_validation: true, ..opts }).unwrap();
        assert_spirv_valid(&valid.as_bytes());
    }
}

#[test]
fn spills_into_a_shared_vgpr_take_its_row() {
    use Arg::{Code, S, V};
    let op = |name, dst, src: &[Arg]| assemble(name, dst, src, Mods::default()).unwrap();
    let spills = |reg: u8, lanes: &[u16]| {
        let mut ops = Vec::new();
        for &k in lanes {
            ops.push(op("s_add_u32", Some(S(1)), &[S(0), Code(128 + k)]));
            ops.push(op("v_writelane_b32", Some(V(reg)), &[S(1), Code(128 + k)]));
        }
        ops.push(op("v_readlane_b32", Some(S(2)), &[V(reg), Code(129)]));
        program(&ops)
    };
    let count = |w: &[u32], op: u32| spirv_insts(w).iter().filter(|(o, _)| *o == op).count();
    let rows = |w: &[u32]| spirv_insts(w).iter().filter(|(o, a)| *o == OP_VARIABLE && a.get(2) == Some(&SC_WORKGROUP)).count();
    // The row is the invariant, not a variable total.
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        vgprs: 32,
        workgroup_size: [64, 1, 1],
        target: Target { gfx: HostGfx::Gfx12, ..Target::default() },
        ..ShaderOptions::default()
    };
    let (few, many): (&[u16], Vec<u16>) = (&[1, 33], (0..24).collect());
    let shared = translate_gfx10_to_spirv(&spills(32, few), &opts).unwrap().words;
    let more_lanes = translate_gfx10_to_spirv(&spills(32, &many), &opts).unwrap().words;
    let private = translate_gfx10_to_spirv(&spills(31, few), &opts).unwrap().words;
    assert_eq!(rows(&shared), 1, "v32 lives in the shared row");
    assert_eq!(rows(&private), 0);
    assert_eq!(count(&more_lanes, OP_VARIABLE), count(&shared, OP_VARIABLE), "no variable a lane");
    assert_eq!(count(&private, OP_GROUP_NON_UNIFORM_SHUFFLE), 1, "the readlane shuffles the register");
    let valid = ShaderOptions { strip_custom_ext_for_validation: true, ..opts };
    for reg in [31, 32] {
        let compiled = translate_gfx10_to_spirv(&spills(reg, few), &valid).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
    }
}

struct OutHost(u64);

impl crate::gfx10::exec::Host for OutHost {
    fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
        false
    }

    fn writable(&mut self, addr: u64, len: usize) -> bool {
        addr == self.0 && len == 4
    }
}

#[test]
fn s_sethalt_preserves_state_and_falls_through() {
    use crate::gfx10::exec::{EXEC, Machine, Program, Wave};

    const OUT: u64 = 0x2000_0000;
    for imm in [0u32, 1u32] {
        for eq in [true, false] {
            let rhs = if eq { 0x1122_3344 } else { 0x1122_3345 };
            let insns = vec![
                assemble("s_mov_b32", Some(Arg::S(4)), &[Arg::Lit(0x1122_3344)], Mods::default()).unwrap(),
                assemble("s_mov_b32", Some(Arg::S(5)), &[Arg::Lit(rhs)], Mods::default()).unwrap(),
                assemble("s_mov_b32", Some(Arg::S(6)), &[Arg::Lit(0x0000_0055)], Mods::default()).unwrap(),
                assemble("s_cmp_eq_u32", None, &[Arg::S(4), Arg::S(5)], Mods::default()).unwrap(),
                assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0x0010_0001)], Mods::default()).unwrap(),
                vec![0xBF8D_0000 | (imm & 0xFFFF)], // s_sethalt imm
                assemble("s_cselect_b32", Some(Arg::S(7)), &[Arg::S(4), Arg::S(6)], Mods::default()).unwrap(),
                assemble("v_add_nc_u32", Some(Arg::V(4)), &[Arg::S(7), Arg::V(4)], Mods::default()).unwrap(),
                assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap(),
                assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap(),
                vec![0xDC70_8000, 0x007D_0402], // global_store_dword v[2:3], v4, off
            ];
            let code = program(&insns);
            let prog = Program::new(&code, false).unwrap();
            assert_eq!(crate::gfx10::form(&prog.insts[5], &prog.fields[5]), "s_sethalt");
            assert_eq!(prog.insts.len(), insns.len() + 1, "decoder falls through past s_sethalt");

            let opts = ShaderOptions {
                stage: ShaderStage::Compute,
                wave64: false,
                workgroup_size: [32, 1, 1],
                ..ShaderOptions::default()
            };
            let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
            assert_spirv_valid(&compiled.as_bytes());
            let mut mem = HashMap::new();
            eval_spirv_lane0(&compiled.words, &mut mem);

            let mut wave = Wave::new(8);
            wave.s[usize::from(EXEC)] = u32::MAX;
            let mut host = OutHost(OUT);
            let mut cpu = Machine::new(&prog, wave, &mut host);
            cpu.run().unwrap();

            let want = (if eq { 0x1122_3344_u32 } else { 0x0000_0055_u32 }).wrapping_add(0x0010_0001);
            assert_eq!(cpu.wave.scc, eq, "interpreter scc across s_sethalt {imm} eq={eq}");
            assert_eq!(cpu.wave.v[4][0], want, "interpreter v4 s_sethalt {imm} eq={eq}");
            assert_eq!(mem.get(&OUT).copied(), Some(want), "translated s_sethalt {imm} eq={eq}");
        }
    }
}

#[test]
fn v_add_f32_abs_omod_matches_interpreter() {
    use crate::gfx10::exec::{EXEC, Machine, Program, Wave};

    const OUT: u64 = 0x2000_0000;
    let pairs: &[(u32, u32)] = &[
        ((-1.5f32).to_bits(), (-2.25f32).to_bits()),
        ((-3.0f32).to_bits(), 1.25f32.to_bits()),
        (0.5f32.to_bits(), (-4.0f32).to_bits()),
        ((-0.0f32).to_bits(), (-0.0f32).to_bits()),
        (f32::NEG_INFINITY.to_bits(), 1.0f32.to_bits()),
        ((f32::MAX * 0.6).to_bits(), (-(f32::MAX * 0.6)).to_bits()),
    ];

    for abs in [1u8, 2, 3] {
        for omod in [1u8, 2, 3] {
            let add = assemble(
                "v_add_f32",
                Some(Arg::V(4)),
                &[Arg::V(0), Arg::V(1)],
                Mods { abs, omod, ..Mods::default() },
            )
            .unwrap();
            for (pair, &(a, b)) in pairs.iter().enumerate() {
                let insns = vec![
                    assemble("v_mov_b32", Some(Arg::V(0)), &[Arg::Lit(a)], Mods::default()).unwrap(),
                    assemble("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit(b)], Mods::default()).unwrap(),
                    add.clone(),
                    assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap(),
                    assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap(),
                    vec![0xDC70_8000, 0x007D_0402], // global_store_dword v[2:3], v4, off
                ];
                let code = program(&insns);
                let prog = Program::new(&code, false).unwrap();
                assert_eq!(crate::gfx10::form(&prog.insts[2], &prog.fields[2]), "v_add_f32 abs omod");

                let opts = ShaderOptions {
                    stage: ShaderStage::Compute,
                    wave64: false,
                    workgroup_size: [32, 1, 1],
                    ..ShaderOptions::default()
                };
                let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
                if pair == 0 {
                    assert_spirv_valid(&compiled.as_bytes());
                }
                let mut mem = HashMap::new();
                eval_spirv_lane0(&compiled.words, &mut mem);

                let mut wave = Wave::new(8);
                wave.s[usize::from(EXEC)] = u32::MAX;
                let mut host = OutHost(OUT);
                let mut cpu = Machine::new(&prog, wave, &mut host);
                cpu.run().unwrap();

                let want = cpu.wave.v[4][0];
                let got = mem[&OUT];
                if f32::from_bits(want).is_nan() {
                    assert!(
                        f32::from_bits(got).is_nan(),
                        "abs={abs} omod={omod} ({a:#010x}, {b:#010x}): got {got:#010x}, want NaN ({want:#010x})"
                    );
                } else {
                    assert_eq!(
                        got, want,
                        "abs={abs} omod={omod} ({a:#010x}, {b:#010x}): translated {got:#010x}, interpreter {want:#010x}"
                    );
                }
            }
        }
    }
}

#[test]
fn image_1d_ops_emit_raw_desc_dim_1d_with_single_coord() {
    use crate::gfx10::{Fields, Operand, exec::Program};

    // (name, mimg w0 with dim=0, mimg w1, expected RADV.raw_desc ext opcode)
    let cases: &[(&str, u32, u32, u32)] = &[
        ("image_load", 0xF000_0F00, 0x0000_0400, RADV_RAW_DESC_UAV_LOAD),
        ("image_store", 0xF020_0F00, 0x0000_0400, RADV_RAW_DESC_UAV_STORE),
        ("image_sample_lz", 0xF09C_0F00, 0x0040_0400, RADV_RAW_DESC_SAMPLE),
        ("image_get_resinfo", 0xF038_0F00, 0x0000_0400, RADV_RAW_DESC_QUERY),
    ];

    for &(expected_name, w0, w1, expected_ext_op) in cases {
        let code = words_to_bytes(&[w0, w1, S_ENDPGM]);
        let prog = Program::new(&code, true).unwrap();
        assert_eq!(prog.insts[0].name(), Some(expected_name));
        match &prog.fields[0] {
            Fields::Image { dim, addr, .. } => {
                assert_eq!(*dim, 0, "{expected_name}: dim must decode as 0 (1D)");
                assert_eq!(
                    addr.as_slice(),
                    &[Operand::Vector { reg: 0, dwords: 1 }],
                    "{expected_name}: 1D image must consume a single address VGPR"
                );
            }
            other => panic!("{expected_name}: expected Fields::Image, got {other:?}"),
        }

        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [64, 1, 1],
            user_sgpr_count: 16,
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        let insts = spirv_insts(&compiled.words);
        let const_u32: HashMap<u32, u32> = insts
            .iter()
            .filter(|&&(op, ops)| op == OP_CONSTANT && ops.len() == 3).map(|&(_op, ops)| (ops[1], ops[2]))
            .collect();
        let raw_ext_id = insts
            .iter()
            .find_map(|&(op, ops)| {
                if op != OP_EXT_INST_IMPORT || ops.len() < 2 {
                    return None;
                }
                let bytes: Vec<u8> = ops[1..]
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .take_while(|&b| b != 0)
                    .collect();
                (bytes == RADV_RAW_DESC_EXT_NAME.as_bytes()).then_some(ops[0])
            })
            .expect("RADV.raw_desc import");
        let matching_flags: Vec<u32> = insts
            .iter()
            .filter(|&&(op, ops)| op == OP_EXT_INST && ops.len() >= 5 && ops[2] == raw_ext_id && ops[3] == expected_ext_op).map(|&(_op, ops)| const_u32[&ops[4]])
            .collect();
        assert_eq!(matching_flags.len(), 1, "{expected_name}: expected one RADV.raw_desc op");
        assert_eq!(
            matching_flags[0] & 0xF,
            RAW_DESC_DIM_1D,
            "{expected_name}: RADV.raw_desc dim must be RAW_DESC_DIM_1D"
        );

        let valid = translate_gfx10_to_spirv(
            &code,
            &ShaderOptions { strip_custom_ext_for_validation: true, ..opts },
        )
        .unwrap();
        assert_spirv_valid(&valid.as_bytes());
    }

    let a16_code = words_to_bytes(&[0xF09C_0F00, 0x4040_0400, S_ENDPGM]);
    let a16_prog = Program::new(&a16_code, true).unwrap();
    assert!(matches!(
        &a16_prog.fields[0],
        Fields::Image { dim: 0, a16: true, addr, .. } if addr.as_slice() == [Operand::Vector { reg: 0, dwords: 1 }]
    ));
    let a16_mod = translate_gfx10_to_spirv(
        &a16_code,
        &ShaderOptions { stage: ShaderStage::Compute, wave64: true, workgroup_size: [64, 1, 1], user_sgpr_count: 16, ..ShaderOptions::default() },
    )
    .unwrap();
    let unpack_count = spirv_insts(&a16_mod.words)
        .iter()
        .filter(|&&(op, ops)| op == OP_EXT_INST && ops[3] == GLSL_UNPACK_HALF_2X16)
        .count();
    assert_eq!(unpack_count, 1, "1D a16 sample unpacks one half coordinate");
}

#[test]
fn card_check_lowers_native_buffer_accesses_both_ways() {
    const RING: u64 = 0x1e_0000_0000;
    let mubuf = |op: u32, by_index: bool| vec![0xE000_0000 | (op & 0x7f) << 18 | (op >> 7) << 25 | if by_index { 1 << 13 } else { 1 << 12 }, 0x8001_0400];
    let rows: [(&str, Vec<u32>); 9] = [
        ("buffer_load_dwordx4", mubuf(0x0e, false)),
        ("buffer_store_dwordx4", mubuf(0x1e, false)),
        ("buffer_load_format_xyzw", mubuf(0x03, true)),
        ("buffer_store_format_xyzw", mubuf(0x07, true)),
        ("buffer_load_format_d16_xyzw", mubuf(0x83, true)),
        ("buffer_store_format_d16_xy", mubuf(0x85, true)),
        // tbuffer_load_format_xy, 32_UINT.
        ("tbuffer_load_format_xy", vec![0xE800_0000 | (20 << 19) | (1 << 16) | (1 << 13), 0x8001_0400]),
        // s_buffer_load_dwordx4 s[8:11], s[4:7], null.
        ("s_buffer_load_dwordx4", vec![0xF400_0000 | (0x0a << 18) | (8 << 6) | 2, 0xFA00_0000]),
        // buffer_load_dword under an EXEC the program sets.
        ("exec, buffer_load_dword", [vec![0xBEFE_040A], mubuf(0x0c, false)].concat()),
    ];
    let gfx12 = ShaderOptions { stage: ShaderStage::Compute, target: Target { gfx: HostGfx::Gfx12, ..Target::default() }, ..ShaderOptions::default() };
    let census = |words: &[u32]| {
        let insts = spirv_insts(words);
        let count = |op| insts.iter().filter(|(o, _)| *o == op).count();
        let ring = insts.iter().any(|(op, args)| *op == OP_CONSTANT && args[2..] == [RING as u32, (RING >> 32) as u32]);
        (find_ext_inst_word_counts(words, RADV_RAW_DESC_EXT_NAME).len(), count(OP_ATOMIC_I_ADD), count(OP_CONVERT_U_TO_PTR), ring)
    };
    for (name, words) in rows {
        let code = words_to_bytes(&[words, vec![S_ENDPGM]].concat());
        let off = translate_gfx10_to_spirv(&code, &gfx12).unwrap().words;
        let idle = ShaderOptions { card_check_program: 7, card_check_takes: true, ..gfx12.clone() };
        assert_eq!(translate_gfx10_to_spirv(&code, &idle).unwrap().words, off, "{name}: the check's other options alone change the module");
        let (card_off, atomics_off, pointers_off, ring_off) = census(&off);
        assert!(card_off >= 1 && atomics_off == 0 && !ring_off, "{name}: off, {card_off} card instructions, {atomics_off} atomics, ring {ring_off}");
        for takes in [false, true] {
            let opts = ShaderOptions { card_check: Some(RING), card_check_program: 7, card_check_takes: takes, ..gfx12.clone() };
            // Not through `spirv-val`, which refuses `RADV.raw_desc`: the card tests build these.
            let on = translate_gfx10_to_spirv(&code, &opts).unwrap();
            let (card, atomics, pointers, ring) = census(&on.words);
            assert_eq!(card, card_off, "{name} (takes {takes}): the card's instructions");
            assert_eq!(atomics, 1, "{name} (takes {takes}): one record site");
            assert!(ring, "{name} (takes {takes}): the ring's address");
            assert!(pointers > pointers_off + 1, "{name} (takes {takes}): {pointers} pointers against {pointers_off}");
        }
    }
}

mod denormals;
mod memory_forms;
mod merged_flow;
mod merged_seeded;
mod nan_conversions;
#[cfg(feature = "op-tally")]
mod op_tally;
mod packed;
mod ray_nodes;
mod register_models;
pub(super) mod simt;
mod typed_norm_loads;
mod w64_reduce;
mod wave64;

#[test]
fn native_s_buffer_load_folds_a_known_soffset_and_passes_a_dynamic_one() {
    // s_buffer_load_dword s20, s[12:15], 0x10  (soffset = null = 0x7d -> 0xFA00_0010)
    // s_buffer_load_dword s21, s[12:15], 0x20  (soffset = null = 0x7d -> 0xFA00_0020)
    // s_buffer_load_dword s22, s[12:15], s4 offset:0x10 (soffset = s4 = 0x04 -> 0x0800_0010)
    let code = [
        0xF420_0506, 0xFA00_0010,
        0xF420_0546, 0xFA00_0020,
        0xF420_0586, 0x0800_0010,
        S_ENDPGM,
    ];
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        workgroup_size: [32, 1, 1],
        target: Target { gfx: HostGfx::Gfx12, ..Target::default() },
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&words_to_bytes(&code), &opts).unwrap();
    let consts: HashMap<u32, u32> = spirv_insts(&compiled.words)
        .into_iter()
        .filter(|(op, a)| *op == OP_CONSTANT && a.len() == 3)
        .map(|(_, a)| (a[1], a[2]))
        .collect();
    let loads: Vec<(u32, Option<u32>, Option<u32>)> = spirv_insts(&compiled.words)
        .into_iter()
        .filter(|(op, a)| *op == OP_EXT_INST && a.len() >= 10 && a[3] == RADV_RAW_DESC_BUFFER_LOAD)
        // args after ext+opcode: [flags(4), desc(5), voff(6), soff(7), index(8), base(9)]
        .map(|(_, a)| (a[5], consts.get(&a[7]).copied(), consts.get(&a[9]).copied()))
        .collect();
    assert_eq!(loads.len(), 3);
    // A known soffset folds into the load's offset; a dynamic one goes to the card beside the immediate.
    let offs: Vec<(Option<u32>, Option<u32>)> = loads.iter().map(|&(_, s, b)| (s, b)).collect();
    assert_eq!(offs, vec![(Some(0x10), Some(0)), (Some(0x20), Some(0)), (None, Some(0x10))]);

    let valid = translate_gfx10_to_spirv(
        &words_to_bytes(&code),
        &ShaderOptions { strip_custom_ext_for_validation: true, ..opts },
    )
    .unwrap();
    assert_spirv_valid(&valid.as_bytes());
}

struct WordRegions<'a>([(u64, &'a [u32]); 2]);

impl crate::gfx10::exec::Host for WordRegions<'_> {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        if out.len() != 4 || !addr.is_multiple_of(4) {
            return false;
        }
        for (base, words) in self.0 {
            if let Some(off) = addr.checked_sub(base)
                && let Some(word) = words.get((off / 4) as usize)
            {
                out.copy_from_slice(&word.to_le_bytes());
                return true;
            }
        }
        false
    }
}

#[test]
fn sbuffer_loads_match_the_interpreter_across_vsharp_rewrites() {
    use crate::gfx10::exec::{EXEC, Machine, Program, Wave};

    const BASE_A: u64 = 0x5000_0000;
    const BASE_B: u64 = 0x5000_1000;
    const OUT: u64 = 0x5000_2000;

    let data_a: [u32; 32] = std::array::from_fn(|i| 0xA000_0000 + i as u32);
    let data_b: [u32; 32] = std::array::from_fn(|i| 0xB000_0000 + i as u32);

    let sbuf = |op: u32, sdata: u8, sbase: u8, soff_code: u8, imm: u32| -> Vec<u32> {
        vec![
            0xF400_0000 | (op << 18) | (u32::from(sdata) << 6) | u32::from(sbase >> 1),
            (u32::from(soff_code) << 25) | (imm & 0x001F_FFFF),
        ]
    };

    let struct_code = program(&[
        sbuf(8, 20, 12, 125, 0x04),
        sbuf(8, 21, 12, 4, 0x00),
        sbuf(9, 22, 12, 4, 0x00),
        sbuf(9, 24, 12, 4, 0x10),
        vec![0x8004_8404], // s_add_u32 s4, s4, 4
        sbuf(9, 26, 12, 4, 0x00),
        vec![0x800C_900C], // s_add_u32 s12, s12, 16
        sbuf(8, 28, 12, 125, 0x00),
    ]);
    for host_gfx in [HostGfx::Gfx10_3, HostGfx::Gfx12] {
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            workgroup_size: [32, 1, 1],
            target: Target { gfx: host_gfx, ..Target::default() },
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&struct_code, &opts).unwrap();
        let insts = spirv_insts(&compiled.words);
        assert_eq!(insts.iter().filter(|(op, _)| *op == OP_U_MUL_EXTENDED).count(), 0, "{host_gfx:?}: the title's V# goes to the card undecoded");

        let valid = translate_gfx10_to_spirv(
            &struct_code,
            &ShaderOptions { strip_custom_ext_for_validation: true, ..opts },
        )
        .unwrap();
        assert_spirv_valid(&valid.as_bytes());
    }

    let mut insns = vec![
        sbuf(8, 20, 0, 125, 0x04),
        sbuf(8, 21, 0, 4, 0x00),
        sbuf(9, 22, 0, 4, 0x00),
        sbuf(9, 24, 0, 4, 0x08),
        vec![0xBF06_8005], // s_cmp_eq_u32 s5, 0
        vec![0xBF85_0001], // s_cbranch_scc1 +1 (skip s_mov_b32)
        vec![0xBE80_0306], // s_mov_b32 s0, s6
        sbuf(8, 26, 0, 4, 0x00),
        vec![0xBE82_0384], // s_mov_b32 s2, 4
        sbuf(8, 27, 0, 125, 0x00),
        // r8: offset 4 is now OOB (8 > 4) — proves s2 clobber invalidated cached V#
        sbuf(8, 28, 0, 125, 0x04),
    ];
    let prefix_code = program(&insns);
    insns.push(assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap());
    insns.push(assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap());
    for k in 0..9u32 {
        insns.push(assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(20 + k as u16)], Mods::default()).unwrap());
        insns.push(vec![0xDC70_8000 | (4 * k), 0x007D_0402]); // global_store_dword v[2:3], v4, off offset:4k
    }
    let full_code = program(&insns);

    for (label, soff, branch_flag, stride, records) in [
        ("in-bounds unstrided, branch not taken", 0x08u32, 0u32, 0u32, 64u32),
        ("in-bounds unstrided, branch taken (V# B)", 0x08, 1, 0, 64),
        ("unaligned soff, partial tail", 0x09, 0, 0, 15),
        ("x1 imm==0 exact OOB boundary", 0x10, 0, 0, 16),
        ("strided buffer", 0x04, 1, 8, 4),
        ("empty buffer", 0x00, 0, 0, 0),
    ] {
        let vsharp = [
            BASE_A as u32,
            ((BASE_A >> 32) as u32 & 0xFFFF) | ((stride & 0x3FFF) << 16),
            records,
            0,
        ];
        let prog = Program::new(&prefix_code, false).unwrap();
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = u32::MAX;
        wave.s[0..4].copy_from_slice(&vsharp);
        wave.s[4] = soff;
        wave.s[5] = branch_flag;
        wave.s[6] = BASE_B as u32;
        let mut host = WordRegions([(BASE_A, &data_a), (BASE_B, &data_b)]);
        let mut cpu = Machine::new(&prog, wave, &mut host);
        cpu.run().unwrap_or_else(|e| panic!("{label}: interpreter: {e}"));
        let expected: Vec<u32> = (0..9).map(|k| cpu.wave.s[20 + k]).collect();

        for (stage, host_gfx) in [
            (ShaderStage::Compute, HostGfx::Gfx10_3),
            (ShaderStage::Compute, HostGfx::Gfx12),
            (ShaderStage::Pixel, HostGfx::Gfx10_3),
        ] {
            let opts = ShaderOptions {
                stage,
                wave64: false,
                workgroup_size: [32, 1, 1],
                user_sgpr_count: 8,
                target: Target { gfx: host_gfx, ..Target::default() },
                ..ShaderOptions::default()
            };
            let compiled = translate_gfx10_to_spirv(&full_code, &opts).unwrap();
            assert!(compiled.uses_raw_desc);
            if stage == ShaderStage::Compute {
                let mut mem: HashMap<u64, u32> = HashMap::new();
                for (k, &w) in data_a.iter().enumerate() {
                    mem.insert(BASE_A + 4 * k as u64, w);
                }
                for (k, &w) in data_b.iter().enumerate() {
                    mem.insert(BASE_B + 4 * k as u64, w);
                }
                let push = [vsharp[0], vsharp[1], vsharp[2], vsharp[3], soff, branch_flag, BASE_B as u32, 0];
                eval_spirv_lane0_with_push(&compiled.words, &push, &mut mem);
                let got: Vec<u32> = (0..9).map(|k| mem.get(&(OUT + 4 * k as u64)).copied().unwrap_or(0)).collect();
                assert_eq!(got, expected, "{label} ({stage:?} {host_gfx:?})");
            } else {
                // A pixel stage passes the title's V# through too: no window over it.
                let insts = spirv_insts(&compiled.words);
                assert!(!insts.iter().any(|(op, _)| matches!(*op, OP_I_ADD_CARRY | OP_I_SUB_BORROW | OP_U_MUL_EXTENDED)));
            }

            let valid = translate_gfx10_to_spirv(
                &full_code,
                &ShaderOptions { strip_custom_ext_for_validation: true, ..opts },
            )
            .unwrap();
            assert_spirv_valid(&valid.as_bytes());
        }
    }
}

#[test]
fn gfx12_tsharp_and_ssharp_shuffles_are_compact_and_valid() {
    let bfe = |v: u32, at: u32, n: u32| (v >> at) & ((1u32 << n) - 1);
    let bfi = |base: u32, v: u32, at: u32, n: u32| {
        let m = ((1u32 << n) - 1) << at;
        (base & !m) | ((v << at) & m)
    };
    let code = [0xF08C_0108, 0x0402_0000, S_ENDPGM];
    // The S# is converted where the program makes it of literals, in s[0:3] here.
    let with_s_sharp = |s_sharp: [u32; 4]| {
        let mut words: Vec<u32> = (0..4u8)
            .flat_map(|k| assemble("s_mov_b32", Some(Arg::S(k)), &[Arg::Lit(s_sharp[usize::from(k)])], Mods::default()).unwrap())
            .collect();
        words.extend(code);
        words_to_bytes(&words)
    };
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        workgroup_size: [32, 1, 1],
        user_sgpr_count: 16,
        target: Target { gfx: HostGfx::Gfx12, ..Target::default() },
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&words_to_bytes(&code), &opts).unwrap();
    let insts = spirv_insts(&compiled.words);
    assert_eq!(insts.iter().filter(|(op, _)| *op == OP_BITFIELD_INSERT).count(), 0);
    assert_eq!(insts.iter().filter(|(op, _)| *op == OP_BITFIELD_U_EXTRACT).count(), 0);

    let valid = translate_gfx10_to_spirv(
        &words_to_bytes(&code),
        &ShaderOptions { strip_custom_ext_for_validation: true, ..opts.clone() },
    )
    .unwrap();
    assert_spirv_valid(&valid.as_bytes());

    // The emitted shuffles against the bit fields moved one at a time, each bit alone and all together.
    for bit in 0..32u32 {
        let x = 1u32 << bit;
        for (t1, t3, [s1, s2, s3]) in [(x, 0, [x, 0, 0]), (0, x, [0, x, 0]), (x, !x, [0, 0, x]), (u32::MAX, u32::MAX, [u32::MAX; 3])] {
            let moved = bfe(t1, 25, 5);
            let base = bfi(bfe(t3, 12, 4), bfe(moved, 3, 1), 4, 1);
            let last = bfi(bfe(t3, 16, 4), bfe(moved, 4, 1), 4, 1);
            let want_t = (bfi(t1, base, 25, 5), bfi(bfi(t3, moved, 12, 3), last, 15, 5));

            let perf_mip = bfe(s1, 24, 4);
            let want_s = [
                bfi(bfi(bfi(0, bfe(s1, 0, 12), 0, 13), bfe(s1, 12, 12), 13, 13), bfe(s1, 28, 4), 28, 4),
                bfi(s2 & 0x2FFF_FFFF, perf_mip, 30, 2),
                bfi(bfi(bfi(0, bfe(perf_mip, 2, 2), 0, 2), bfe(s3, 0, 12), 18, 12), bfe(s3, 30, 2), 30, 2),
            ];

            let mut sgprs = [0; 16];
            (sgprs[9], sgprs[11]) = (t1, t3);
            let converted = translate_gfx10_to_spirv(&with_s_sharp([0, s1, s2, s3]), &opts).unwrap();
            let (t, s) = sampled_descriptors(&converted.words, &sgprs);
            assert_eq!((t[1], t[3]), want_t, "T# {t1:#010x} {t3:#010x}");
            assert_eq!(s[1..], want_s, "S# {s1:#010x} {s2:#010x} {s3:#010x}");
        }
    }
}

#[test]
fn table_cbv_lowering_matches_interpreter_on_partial_and_strided_loads() {
    use crate::gfx10::exec::{EXEC, Machine, Program, Wave};
    use crate::native::{ResourceType, RootType, UsedResource};
    use super::HashedTableCbvs;

    const TABLE: u64 = 0x4200_0000;
    const DATA: u64 = TABLE + 256;
    const OUT: u64 = TABLE - 1024;
    const TABLE_OFF: u32 = 0x40;

    let samples: [u32; 24] = std::array::from_fn(|i| 0x1100_0000 + (i as u32 + 1) * 11);

    let make_program = |dwords: u8, imm_offset: u32| -> Vec<u8> {
        let op = match dwords {
            1 => 8u32,
            2 => 9,
            4 => 10,
            8 => 11,
            16 => 12,
            _ => unreachable!(),
        };
        let mut insns = vec![
            vec![0xbe88_0304, 0xbe89_0380],                                              // s8 = s4, s9 = 0
            vec![0xf408_0304, (125u32 << 25) | (TABLE_OFF & 0x001F_FFFF)],               // s_load_dwordx4 s[12:15], s[8:9], TABLE_OFF
            vec![0xf400_0506 | (op << 18), (125u32 << 25) | (imm_offset & 0x001F_FFFF)], // s_buffer_load_dword* s[20:..], s[12:15], imm_offset
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap(),
        ];
        for k in 0..u32::from(dwords) {
            insns.push(assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(20 + k as u16)], Mods::default()).unwrap());
            insns.push(vec![0xDC70_8000 | (4 * k), 0x007D_0402]); // global_store_dword v[2:3], v4, off offset:4k
        }
        program(&insns)
    };

    let cbv = UsedResource {
        kind: ResourceType::Cbv,
        root: RootType::Table,
        table_offset_dwords: TABLE_OFF / 4,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 4,
        slot: 0,
    };

    struct Case {
        label: &'static str,
        dwords: u8,
        imm_offset: u32,
        w0: u32,
        stride: u32,
        records: u32,
    }
    let mut cases = Vec::new();
    for extent in [16u32, 12, 8, 4, 0, 3, 7, 11, 15] {
        cases.push(Case { label: "x4 offset 0", dwords: 4, imm_offset: 0, w0: DATA as u32, stride: 0, records: extent });
    }
    cases.extend([
        Case { label: "x4 offset 4 extent 12", dwords: 4, imm_offset: 4, w0: DATA as u32, stride: 0, records: 12 },
        Case { label: "x4 offset 7 unaligned extent 15", dwords: 4, imm_offset: 7, w0: DATA as u32 | 3, stride: 0, records: 15 },
        Case { label: "x1 offset 8 extent 12", dwords: 1, imm_offset: 8, w0: DATA as u32, stride: 0, records: 12 },
        Case { label: "x1 offset 8 extent 11", dwords: 1, imm_offset: 8, w0: DATA as u32, stride: 0, records: 11 },
        Case { label: "x2 offset 0 extent 4", dwords: 2, imm_offset: 0, w0: DATA as u32, stride: 0, records: 4 },
        Case { label: "x2 offset 0 extent 8", dwords: 2, imm_offset: 0, w0: DATA as u32, stride: 0, records: 8 },
        Case { label: "x8 offset 4 partial 20", dwords: 8, imm_offset: 4, w0: DATA as u32, stride: 0, records: 20 },
        Case { label: "x16 offset 0 partial 35", dwords: 16, imm_offset: 0, w0: DATA as u32, stride: 0, records: 35 },
        Case { label: "x16 offset 0 full 64", dwords: 16, imm_offset: 0, w0: DATA as u32, stride: 0, records: 64 },
        Case { label: "x4 strided partial 1x12", dwords: 4, imm_offset: 0, w0: DATA as u32, stride: 12, records: 1 },
        Case { label: "x4 strided >4GiB 0x20000001x8", dwords: 4, imm_offset: 8, w0: DATA as u32, stride: 8, records: 0x2000_0001 },
        Case { label: "x16 strided max 0xffffffffx0x3fff", dwords: 16, imm_offset: 0, w0: DATA as u32, stride: 0x3fff, records: 0xffff_ffff },
        Case { label: "x4 null descriptor", dwords: 4, imm_offset: 0, w0: 0, stride: 0, records: 0 },
    ]);

    let push = [0, 0, 0, 0, TABLE as u32, 0, 0, 0];

    for case in &cases {
        let code = make_program(case.dwords, case.imm_offset);
        let vsharp = if case.w0 == 0 {
            [0; 4]
        } else {
            [
                case.w0,
                ((DATA >> 32) as u32 & 0xFFFF) | ((case.stride & 0x3FFF) << 16),
                case.records,
                0,
            ]
        };

        let prefix_code = program(&[
            vec![0xbe88_0304, 0xbe89_0380],
            vec![0xf408_0304, (125u32 << 25) | (TABLE_OFF & 0x001F_FFFF)],
            vec![
                0xf400_0506 | (match case.dwords { 1 => 8u32, 2 => 9, 4 => 10, 8 => 11, _ => 12 } << 18),
                (125u32 << 25) | (case.imm_offset & 0x001F_FFFF),
            ],
        ]);
        let prog = Program::new(&prefix_code, false).unwrap();
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = u32::MAX;
        wave.s[4] = TABLE as u32;
        let mut host = WordRegions([(TABLE + u64::from(TABLE_OFF), &vsharp), (DATA, &samples)]);
        let mut cpu = Machine::new(&prog, wave, &mut host);
        cpu.run().unwrap_or_else(|e| panic!("{} (records={}): interpreter: {e}", case.label, case.records));
        let expected: Vec<u32> = (0..usize::from(case.dwords)).map(|k| cpu.wave.s[20 + k]).collect();

        let configs = [
            ("sw-base", HostGfx::Gfx10_3, true, false, false),
            ("sw-cbv", HostGfx::Gfx10_3, true, true, false),
            ("sw-cbv-rebased", HostGfx::Gfx10_3, true, true, true),
            ("native-base", HostGfx::Gfx12, false, false, false),
            ("native-cbv", HostGfx::Gfx12, false, true, false),
        ];
        for (mode, host_gfx, full_buffers, specialize, rebased) in configs {
            let target = if rebased {
                Target {
                    gfx: host_gfx,
                    descriptors: super::Descriptors::Indexed,
                    addresses: super::Addresses::Rebased,
                    ..Target::default()
                }
            } else {
                Target { gfx: host_gfx, ..Target::default() }
            };
            let opts = ShaderOptions {
                stage: ShaderStage::Compute,
                wave64: false,
                workgroup_size: [32, 1, 1],
                user_sgpr_count: 8,
                target,
                full_buffers,
                table_cbvs: if specialize { HashedTableCbvs(vec![cbv]) } else { HashedTableCbvs::default() },
                ..ShaderOptions::default()
            };
            let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
            if full_buffers {
                assert_spirv_valid(&compiled.as_bytes());
            } else {
                assert!(compiled.uses_raw_desc);
            }
            if rebased {
                // Only the `dwords` trailing `global_store_dword` arena guards emit selection merges;
                // the rebased table CBV load itself emits 0 merges and 0 phis.
                assert_eq!(
                    count_op(&compiled.words, OP_SELECTION_MERGE),
                    usize::from(case.dwords),
                    "{} [{mode}]: rebased table CBV loads must add no selection merges",
                    case.label
                );
                assert_eq!(
                    count_op(&compiled.words, OP_PHI),
                    0,
                    "{} [{mode}]: rebased table CBV loads must emit no phis",
                    case.label
                );
            }
            let mut mem: HashMap<u64, u32> = HashMap::new();
            mem.insert(0, 0xDEAD_BEEF);
            for (k, &w) in vsharp.iter().enumerate() {
                mem.insert(TABLE + u64::from(TABLE_OFF) + 4 * k as u64, w);
            }
            for (k, &w) in samples.iter().enumerate() {
                mem.insert(DATA + 4 * k as u64, w);
            }
            for k in 0..u64::from(case.dwords) {
                mem.insert(OUT + 4 * k, 0xa5a5_a5a5);
            }
            if rebased {
                let first = DATA + u64::from(case.imm_offset & !3);
                let bytes = 4 * expected.iter().take_while(|&&w| w != 0).count() as u64;
                EVAL_SPACE.set(first + bytes);
                EVAL_LOADS.set(Some(Vec::new()));
            }
            eval_spirv_lane0_with_push(&compiled.words, &push, &mut mem);
            if rebased {
                let end = EVAL_SPACE.replace(0);
                let loads = EVAL_LOADS.take().unwrap();
                let table = TABLE + u64::from(TABLE_OFF);
                let first = DATA + u64::from(case.imm_offset & !3);
                // Out-of-bounds words intentionally redirect to arena offset 0 (`(0, 4)`) and are
                // masked to zero by `OpSelect`; no other out-of-range read may occur.
                assert!(loads.iter().all(|&(at, n)| {
                    (at == 0 && n == 4)
                        || (at >= table && at + n <= table + 16)
                        || (at >= first && at + n <= end)
                }), "{}: {loads:x?}", case.label);
            }
            let got: Vec<u32> = (0..u64::from(case.dwords)).map(|k| mem[&(OUT + 4 * k)]).collect();
            assert_eq!(
                got, expected,
                "{} (records={}) [{mode}]: got {got:#x?}, interpreter {expected:#x?}",
                case.label, case.records
            );
        }
    }
}

#[test]
fn rebased_table_cbv_clamps_to_arena_bounds_without_branches() {
    use crate::native::{ResourceType, RootType, UsedResource};
    use super::HashedTableCbvs;

    // Arrange
    const ARENA_SIZE: u64 = 0x4200_1000;
    const TABLE: u64 = 0x4200_0000;
    const OUT: u64 = 0x4200_0400;
    const TABLE_OFF: u32 = 0x40;
    let code = program(&[
        vec![0xbe88_0304, 0xbe89_0380],                                       // s8 = s4, s9 = 0
        vec![0xf408_0304, (125u32 << 25) | (TABLE_OFF & 0x001F_FFFF)],        // s_load_dwordx4 s[12:15], s[8:9], TABLE_OFF
        vec![0xf400_0506 | (10u32 << 18), 125u32 << 25],                      // s_buffer_load_dwordx4 s[20:23], s[12:15], 0
        assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap(),
        assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap(),
        assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(20)], Mods::default()).unwrap(),
        vec![0xDC70_8000, 0x007D_0402],
        assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(21)], Mods::default()).unwrap(),
        vec![0xDC70_8004, 0x007D_0402],
        assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(22)], Mods::default()).unwrap(),
        vec![0xDC70_8008, 0x007D_0402],
        assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(23)], Mods::default()).unwrap(),
        vec![0xDC70_800C, 0x007D_0402],
    ]);
    let cbv = UsedResource {
        kind: ResourceType::Cbv,
        root: RootType::Table,
        table_offset_dwords: TABLE_OFF / 4,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 4,
        slot: 0,
    };
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        user_sgpr_count: 8,
        target: Target {
            gfx: HostGfx::Gfx10_3,
            addresses: super::Addresses::Rebased,
            descriptors: super::Descriptors::Indexed,
            ..Target::default()
        },
        full_buffers: true,
        table_cbvs: HashedTableCbvs(vec![cbv]),
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let push = [0, 0, 0, 0, TABLE as u32, 0, 0, 0];

    struct Case {
        label: &'static str,
        base: u64,
        records: u32,
        want: [u32; 4],
    }
    let cases = [
        Case {
            label: "straddles arena end (2 in-bounds words, 2 past arena)",
            base: ARENA_SIZE - 8,
            records: 16,
            want: [0x1122_3344, 0x5566_7788, 0, 0],
        },
        Case {
            label: "starts exactly at arena end",
            base: ARENA_SIZE,
            records: 16,
            want: [0, 0, 0, 0],
        },
        Case {
            label: "high address near 48-bit limit does not wrap",
            base: 0x0000_FFFF_FFFF_FFF0,
            records: 16,
            want: [0, 0, 0, 0],
        },
    ];

    // Act & Assert
    // Only the 4 trailing `global_store_dword` arena guards emit selection merges.
    assert_eq!(count_op(&compiled.words, OP_SELECTION_MERGE), 4);
    assert_eq!(count_op(&compiled.words, OP_PHI), 0);
    for case in cases {
        let mut mem: HashMap<u64, u32> = HashMap::new();
        mem.insert(0, 0xDEAD_BEEF);
        mem.insert(ARENA_SIZE - 8, 0x1122_3344);
        mem.insert(ARENA_SIZE - 4, 0x5566_7788);
        let vsharp = [case.base as u32, ((case.base >> 32) as u32) & 0xFFFF, case.records, 0];
        for (k, &w) in vsharp.iter().enumerate() {
            mem.insert(TABLE + u64::from(TABLE_OFF) + 4 * k as u64, w);
        }
        for k in 0..4u64 {
            mem.insert(OUT + 4 * k, 0xa5a5_a5a5);
        }
        EVAL_SPACE.set(ARENA_SIZE);
        EVAL_LOADS.set(Some(Vec::new()));
        eval_spirv_lane0_with_push(&compiled.words, &push, &mut mem);
        EVAL_SPACE.set(0);
        let loads = EVAL_LOADS.take().unwrap();
        assert!(
            loads.iter().all(|&(addr, bytes)| addr.checked_add(bytes).is_some_and(|e| e <= ARENA_SIZE)),
            "{}: read outside arena: {loads:x?}",
            case.label
        );
        let got = [mem[&OUT], mem[&(OUT + 4)], mem[&(OUT + 8)], mem[&(OUT + 12)]];
        assert_eq!(got, case.want, "{}", case.label);
    }
}

#[test]
fn title_and_host_tsharp_round_trip() {
    let host_t = [
        0x1234_5678,
        0xCAFE_BABE,
        0x00FF_00FF,
        0x900F_AFAC,
        0x0000_0001,
        0x0020_0000,
        0x0000_0000,
        0x0000_0000,
    ];
    for gfx in [HostGfx::Gfx10_3, HostGfx::Gfx11, HostGfx::Gfx12] {
        let title = gfx.title_tsharp(host_t);
        assert_eq!(gfx.host_tsharp(title), host_t, "T# round-trip failed for {gfx:?}");
    }
}

/// A vertex program's load by index on the card's own instruction stops at the exact bytes of the
/// view the host staged, as the translation's `Bounds::vertex` does: it reads the IA
/// table's extents beside its V#s. Without the switch nothing of it is there.
#[test]
fn native_vertex_loads_stop_at_the_staged_view_extent() {
    let table_bytes = 16 * u64::from(crate::native::VERTEX_TABLE_ENTRIES);
    for (name, load) in [
        // buffer_load_format_xyzw v[4:7], v0, s[4:7], 0 idxen
        ("buffer_load_format_xyzw", [0xE00C_2000, 0x8001_0400]),
        // buffer_load_dwordx2 v[4:5], v0, s[4:7], 0 idxen
        ("buffer_load_dwordx2", [0xE034_2000, 0x8001_0400]),
    ] {
        let code = words_to_bytes(&[load[0], load[1], S_ENDPGM]);
        for extents in [false, true] {
            let opts = ShaderOptions {
                stage: ShaderStage::Vertex,
                target: Target { gfx: HostGfx::Gfx12, ..Target::default() },
                vertex_buffer_extents: super::HashedVertexExtents(extents),
                ..ShaderOptions::default()
            };
            let shader = translate_gfx10_to_spirv(&code, &opts).unwrap();
            let calls: Vec<u32> = find_ext_inst_word_counts(&shader.words, RADV_RAW_DESC_EXT_NAME).iter().map(|&(op, _)| op).collect();
            assert_eq!(calls, [RADV_RAW_DESC_BUFFER_LOAD], "{name}: the card's own load");
            assert_eq!(has_u64_constant(&shader.words, table_bytes), extents, "{name}, extents {extents}: the view's bytes are read");
        }
    }
}

#[test]
fn native_typed_unaligned_offset_lowering() {
    let mubuf = |op: u32, idxen: bool, offen: bool, offset: u16, soff: u32| -> Vec<u32> {
        let w0 = 0xE000_0000
            | (op & 0x7f) << 18
            | (op >> 7) << 25
            | u32::from(idxen) << 13
            | u32::from(offen) << 12
            | u32::from(offset & 0x0fff);
        let w1 = (soff & 0xff) << 24 | 0x0001_0400;
        vec![w0, w1, S_ENDPGM]
    };
    let mtbuf = |op: u32, fmt: u32, idxen: bool, offen: bool, offset: u16, soff: u32| -> Vec<u32> {
        let w0 = (0x3a << 26)
            | ((fmt & 0x7f) << 19)
            | ((op & 7) << 16)
            | u32::from(idxen) << 13
            | u32::from(offen) << 12
            | u32::from(offset & 0x0fff);
        let w1 = (soff & 0xff) << 24 | (((op >> 3) & 1) << 21) | 0x0001_0400;
        vec![w0, w1, S_ENDPGM]
    };
    let inspect = |words: &[u32]| {
        let insts = spirv_insts(words);
        let votes = insts.iter().filter(|(op, _)| *op == OP_GROUP_NON_UNIFORM_ANY).count();
        let atomics = insts.iter().filter(|(op, _)| *op == OP_ATOMIC_I_ADD).count();
        let calls: Vec<u32> = find_ext_inst_word_counts(words, RADV_RAW_DESC_EXT_NAME)
            .into_iter()
            .map(|(op, _)| op)
            .collect();
        let mut constants = HashMap::new();
        let mut tables: Vec<Vec<Option<u32>>> = Vec::new();
        for (op, args) in &insts {
            if *op == OP_CONSTANT && args.len() == 3 {
                constants.insert(args[1], args[2]);
            } else if *op == OP_CONSTANT_COMPOSITE {
                tables.push(args[2..].iter().map(|id| constants.get(id).copied()).collect());
            }
        }
        // Every V# FORMAT written at bit 12, by its width.
        let formats: Vec<u32> = insts
            .iter()
            .filter(|(op, args)| *op == OP_BITFIELD_INSERT && constants.get(&args[4]) == Some(&12))
            .map(|(_, args)| constants[&args[5]])
            .collect();
        (calls, votes, atomics, tables, formats)
    };

    for (label, fmt_bits, opts) in [
        ("gfx10_3", 7, ShaderOptions { stage: ShaderStage::Compute, target: Target { gfx: HostGfx::Gfx10_3, ..Target::default() }, ..ShaderOptions::default() }),
        ("gfx12", 6, ShaderOptions { stage: ShaderStage::Compute, target: Target { gfx: HostGfx::Gfx12, ..Target::default() }, ..ShaderOptions::default() }),
        ("gfx11", 6, ShaderOptions { stage: ShaderStage::Compute, target: Target { gfx: HostGfx::Gfx11, gfx11_native_buffers: true, ..Target::default() }, ..ShaderOptions::default() }),
    ] {
        for (case, prog) in [
            ("mubuf_idxen_aligned", mubuf(3, true, false, 0, 128)),
            ("mubuf_store_idxen_aligned", mubuf(7, true, false, 0, 128)),
            ("mtbuf_8_unorm_offen", mtbuf(3, 1, false, true, 0, 128)),
            ("mtbuf_16x4_aligned_off4", mtbuf(3, 71, true, false, 4, 128)),
        ] {
            let shader = translate_gfx10_to_spirv(&words_to_bytes(&prog), &opts).unwrap();
            let (calls, votes, _, _, formats) = inspect(&shader.words);
            assert!(!formats.is_empty() && formats.iter().all(|&w| w == fmt_bits), "{label}/{case}: V# FORMAT widths {formats:?}");
            assert_eq!(calls.len(), 1, "{label}/{case}: single native op");
            assert_eq!(votes, 0, "{label}/{case}: no unaligned fallback emitted");
        }

        for (case, prog, op_id) in [
            ("mubuf_load_offen", mubuf(3, false, true, 0, 128), RADV_RAW_DESC_BUFFER_LOAD),
            ("mubuf_store_offen", mubuf(7, false, true, 0, 128), RADV_RAW_DESC_BUFFER_STORE),
            ("mubuf_d16_load_offen", mubuf(0x83, false, true, 0, 128), RADV_RAW_DESC_BUFFER_LOAD),
            ("mubuf_d16_store_x_offen", mubuf(0x84, false, true, 0, 128), RADV_RAW_DESC_BUFFER_STORE),
            ("mubuf_load_soff", mubuf(3, true, false, 0, 8), RADV_RAW_DESC_BUFFER_LOAD),
            ("mubuf_load_inst_off2", mubuf(3, true, false, 2, 128), RADV_RAW_DESC_BUFFER_LOAD),
        ] {
            let shader = translate_gfx10_to_spirv(&words_to_bytes(&prog), &opts).unwrap();
            let (calls, votes, _, tables, formats) = inspect(&shader.words);
            assert!(!formats.is_empty() && formats.iter().all(|&w| w == fmt_bits), "{label}/{case}: V# FORMAT widths {formats:?}");
            assert_eq!(calls, vec![op_id, op_id, op_id], "{label}/{case}: fast + raw32 + split-channel ops");
            assert!(votes >= 2, "{label}/{case}: wave-uniform unaligned + handled guards");
            assert!(
                !tables.iter().any(|t| t.len() == 79),
                "{label}/{case}: dynamic split metadata computed via scalar ALU without 79-entry rodata LUT"
            );
        }

        for (case, prog, min_loads) in [
            ("mtbuf_16x4_off2", mtbuf(3, 71, true, false, 2, 128), 10), // fast + split + 8x u8 static odd-byte
            ("mtbuf_10_10_10_2_off1", mtbuf(3, 50, true, false, 1, 128), 5), // fast + 4x u8 static decode
            ("mtbuf_32x2_soff", mtbuf(3, 64, true, false, 0, 8), 2), // fast + raw32
            ("mtbuf_8x4_off1", mtbuf(3, 60, true, false, 1, 128), 2), // fast + split-1B only
        ] {
            let shader = translate_gfx10_to_spirv(&words_to_bytes(&prog), &opts).unwrap();
            let (calls, votes, _, tables, formats) = inspect(&shader.words);
            assert!(!formats.is_empty() && formats.iter().all(|&w| w == fmt_bits), "{label}/{case}: V# FORMAT widths {formats:?}");
            assert!(calls.len() >= min_loads && calls.iter().all(|&op| op == RADV_RAW_DESC_BUFFER_LOAD), "{label}/{case}: {calls:?}");
            assert!(votes >= 2, "{label}/{case}: wave-uniform guards");
            assert!(!tables.iter().any(|t| t.len() == 79), "{label}/{case}: static MTBUF needs no dynamic split table");
        }

        // 4. card_check invariant: still exactly 1 atomic record site per access even on offen.
        const RING: u64 = 0x1e_0000_0000;
        let check_opts = ShaderOptions { card_check: Some(RING), ..opts.clone() };
        for prog in [mubuf(3, false, true, 0, 128), mubuf(7, false, true, 0, 128)] {
            let shader = translate_gfx10_to_spirv(&words_to_bytes(&prog), &check_opts).unwrap();
            let (_, _, atomics, _, _) = inspect(&shader.words);
            assert_eq!(atomics, 1, "{label}: card_check keeps 1 atomic site per access");
        }
    }
}

/// A structured `V#` turned into a raw view (`s_and_b32 w1, 0xc000ffff`,
/// `s_or_b32 w3, 0x30000000`) has stride 0 and `OOB_SELECT` 3 whatever the table held, so
/// `buffer_modes` folds them. The folded software path must read what the interpreter reads,
/// in and out of range.
#[test]
fn known_raw_view_buffer_reads_match_interpreter() {
    use crate::gfx10::exec::{EXEC, Machine, Program, Wave};

    const TABLE: u64 = 0x4200_0000;
    const DATA: u64 = TABLE + 256;
    const OUT: u64 = TABLE + 1024;
    const TABLE_OFF: u32 = 0x40;
    let samples: [u32; 16] = std::array::from_fn(|i| 0x2200_0000 + (i as u32 + 1) * 13);

    let s = |op: &str, d: u8, a: Arg, b: Arg| assemble(op, Some(Arg::S(d)), &[a, b], Mods::default()).unwrap();
    // The title's raw-view idiom on the V# in s[12:15], then one dword read at v0 (+ imm offset).
    let prefix = |imm: u32, idxen: bool| -> Vec<Vec<u32>> {
        vec![
            vec![0xbe88_0304, 0xbe89_0380],                                // s8 = s4, s9 = 0
            vec![0xf408_0304, (125u32 << 25) | (TABLE_OFF & 0x001F_FFFF)], // s_load_dwordx4 s[12:15], s[8:9], TABLE_OFF
            s("s_bfe_u32", 10, Arg::S(13), Arg::Lit(0x000e_0010)),
            s("s_max_u32", 10, Arg::S(10), Arg::Code(129)),
            s("s_and_b32", 15, Arg::S(15), Arg::Lit(0xcfff_ffff)),
            s("s_mul_i32", 14, Arg::S(14), Arg::S(10)),
            s("s_or_b32", 15, Arg::S(15), Arg::Lit(0x3000_0000)),
            s("s_and_b32", 13, Arg::S(13), Arg::Lit(0xc000_ffff)),
            // buffer_load_dword v1, v0, s[12:15], 0 offen|idxen offset:imm
            vec![0xE030_0000 | if idxen { 0x2000 } else { 0x1000 } | (imm & 0xFFF), 0x8003_0100],
        ]
    };

    struct Case {
        label: &'static str,
        imm: u32,
        v0: u32,
        idxen: bool,
        vsharp: [u32; 4],
    }
    let hi = (DATA >> 32) as u32 & 0xFFFF;
    let structured = |stride: u32, elems: u32, oob: u32| [DATA as u32, hi | (stride << 16), elems, oob << 28];
    let cases = [
        Case { label: "structured 16 x 2, first dword", imm: 0, v0: 0, idxen: false, vsharp: structured(16, 2, 1) },
        Case { label: "structured 16 x 2, last dword", imm: 0, v0: 28, idxen: false, vsharp: structured(16, 2, 1) },
        Case { label: "structured 16 x 2, one past", imm: 0, v0: 32, idxen: false, vsharp: structured(16, 2, 1) },
        Case { label: "structured 12 x 3, imm offset at the edge", imm: 4, v0: 28, idxen: false, vsharp: structured(12, 3, 0) },
        Case { label: "structured 12 x 3, imm offset past", imm: 8, v0: 28, idxen: false, vsharp: structured(12, 3, 0) },
        Case { label: "raw table V# (stride 0 kept as 1)", imm: 0, v0: 8, idxen: false, vsharp: structured(0, 12, 3) },
        Case { label: "stride 0x3fff, OOB_SELECT 2 in the table", imm: 0, v0: 60, idxen: false, vsharp: structured(0x3fff, 1, 2) },
        Case { label: "no records", imm: 0, v0: 0, idxen: false, vsharp: structured(16, 0, 1) },
        Case { label: "null V#", imm: 0, v0: 0, idxen: false, vsharp: [0; 4] },
        Case { label: "idxen: the index scales by stride 0", imm: 4, v0: 5, idxen: true, vsharp: structured(16, 2, 1) },
    ];

    let push = [0, 0, 0, 0, TABLE as u32, 0, 0, 0];
    for case in &cases {
        let mut insns = prefix(case.imm, case.idxen);
        insns.insert(0, assemble("v_mov_b32", Some(Arg::V(0)), &[Arg::Lit(case.v0)], Mods::default()).unwrap());
        let prog = Program::new(&program(&insns), false).unwrap();
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = u32::MAX;
        wave.s[4] = TABLE as u32;
        let mut host = WordRegions([(TABLE + u64::from(TABLE_OFF), &case.vsharp), (DATA, &samples)]);
        let mut cpu = Machine::new(&prog, wave, &mut host);
        cpu.run().unwrap_or_else(|e| panic!("{}: interpreter: {e}", case.label));
        let expected = cpu.wave.v[1][0];

        insns.push(assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap());
        insns.push(assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap());
        insns.push(vec![0xDC70_8000, 0x007D_0102]); // global_store_dword v[2:3], v1, off
        let code = program(&insns);

        let cfg = super::cfg::Cfg::build(&code, false, 0).unwrap();
        let known = super::buffer_modes::analyze(&cfg, false);
        assert_eq!(known.len(), 1, "{}: the read's V# fields are known", case.label);
        assert!(
            known.values().all(|k| k.oob_select == Some(3) && k.stride == Some(0)),
            "{}: {known:?}",
            case.label
        );

        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            user_sgpr_count: 8,
            target: Target { gfx: HostGfx::Gfx10_3, ..Target::default() },
            full_buffers: true,
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        let mut mem: HashMap<u64, u32> = HashMap::new();
        for (k, &w) in case.vsharp.iter().enumerate() {
            mem.insert(TABLE + u64::from(TABLE_OFF) + 4 * k as u64, w);
        }
        for (k, &w) in samples.iter().enumerate() {
            mem.insert(DATA + 4 * k as u64, w);
        }
        mem.insert(OUT, 0xa5a5_a5a5);
        eval_spirv_lane0_with_push(&compiled.words, &push, &mut mem);
        assert_eq!(mem[&OUT], expected, "{}: got {:#x}, interpreter {expected:#x}", case.label, mem[&OUT]);
    }
}

#[test]
fn known_raw_view_folds_gfx11_and_gfx12_native_buffers() {
    use super::ops::{OP_I_MUL, OP_TYPE_INT};

    let s = |op: &str, d: u8, a: Arg, b: Arg| assemble(op, Some(Arg::S(d)), &[a, b], Mods::default()).unwrap();
    let count_u64_muls = |words: &[u32]| -> usize {
        let Some(ty) = spirv_ops(words).find_map(|inst| match inst {
            (OP_TYPE_INT, [ty, 64, 0]) => Some(*ty),
            _ => None,
        }) else { return 0 };
        spirv_ops(words).filter(|(op, args)| *op == OP_I_MUL && args.first() == Some(&ty)).count()
    };

    let make_prog = |known: bool, buf_inst: Vec<u32>| -> Vec<u8> {
        let mut insns = vec![
            vec![0xbe88_0304, 0xbe89_0380],                  // s8 = s4, s9 = 0
            vec![0xf408_0304, (125u32 << 25) | 0x40],        // s_load_dwordx4 s[12:15], s[8:9], 0x40
        ];
        if known {
            insns.push(s("s_or_b32", 15, Arg::S(15), Arg::Lit(0x3000_0000)));
            insns.push(s("s_and_b32", 13, Arg::S(13), Arg::Lit(0xc000_ffff)));
        }
        insns.push(buf_inst);
        program(&insns)
    };

    let typed_offen = vec![0xE00C_1000, 0x8003_0400]; // buffer_load_format_xyzw v[4:7], v0, s[12:15], 0 offen
    let typed_plain = vec![0xE00C_0000, 0x8003_0400]; // buffer_load_format_xyzw v[4:7], v0, s[12:15], 0
    let mtbuf_offen = vec![0xE800_1000 | (77u32 << 19), 0x8003_0400 | (3u32 << 16)]; // tbuffer_load_format_xyzw fmt=77 offen
    let raw_idxen = vec![0xE038_2000, 0x8003_0400]; // buffer_load_dwordx4 v[4:7], v0, s[12:15], 0 idxen
    let atomic_offen = vec![0xE0CC_1000, 0x8003_0400]; // buffer_atomic_add v4, v0, s[12:15], 0 offen

    for host_gfx in [HostGfx::Gfx11, HostGfx::Gfx12] {
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            user_sgpr_count: 8,
            target: Target { gfx: host_gfx, ..Target::default() },
            ..ShaderOptions::default()
        };
        for (label, inst, check_no_u64_mul) in [
            ("typed_offen", typed_offen.clone(), true),
            ("typed_plain", typed_plain.clone(), true),
            ("mtbuf_offen", mtbuf_offen.clone(), true),
            ("raw_idxen", raw_idxen.clone(), false),
            ("atomic_offen", atomic_offen.clone(), false),
        ] {
            let known_code = make_prog(true, inst.clone());
            let unknown_code = make_prog(false, inst);
            let cfg = super::cfg::Cfg::build(&known_code, false, 0).unwrap();
            let modes = super::buffer_modes::analyze(&cfg, false);
            assert_eq!(modes.len(), 1, "{host_gfx:?}/{label}: expected 1 known access, got {modes:?}");
            let m = *modes.values().next().unwrap();
            assert_eq!(m.oob_select, Some(3), "{host_gfx:?}/{label}");
            assert_eq!(m.stride, Some(0), "{host_gfx:?}/{label}");

            let folded = translate_gfx10_to_spirv(&known_code, &opts).unwrap();
            let plain = translate_gfx10_to_spirv(&unknown_code, &opts).unwrap();
            assert!(folded.words.len() < plain.words.len(), "{host_gfx:?}/{label}: folded {} not smaller than plain {}", folded.words.len(), plain.words.len());
            if check_no_u64_mul {
                assert_eq!(count_u64_muls(&folded.words), 0, "{host_gfx:?}/{label}: folded typed access must emit zero 64-bit multiplies");
                assert!(count_u64_muls(&plain.words) >= 1, "{host_gfx:?}/{label}: unknown typed access baseline emits 64-bit idx*stride");
            }
        }
    }
}

#[test]
fn buffer_modes_indirect_jump_stays_sound() {
    let s = |op: &str, d: u8, a: Arg, b: Arg| assemble(op, Some(Arg::S(d)), &[a, b], Mods::default()).unwrap();
    // Block 0 sets s13/s15 to raw-view and jumps to block 1; block 1 has an indirect s_setpc_b64
    // (dynamic target) after reading s[12:15]. Because the program contains an IndirectJump,
    // cross-block knowledge must not leak into block 1, while intra-block writes still fold.
    let cross_block = program(&[
        s("s_or_b32", 15, Arg::S(15), Arg::Lit(0x3000_0000)),
        s("s_and_b32", 13, Arg::S(13), Arg::Lit(0xc000_ffff)),
        vec![0xBF82_0000],                                 // s_branch +0 (splits into block 1)
        vec![0xE030_1000, 0x8003_0400],                    // buffer_load_dword v4, v0, s[12:15], 0 offen
        vec![0xBE80_2004],                                 // s_setpc_b64 s[4:5] (IndirectJump)
    ]);
    let cfg = super::cfg::Cfg::build(&cross_block, false, 0).unwrap();
    assert!(super::buffer_modes::analyze(&cfg, false).is_empty(), "cross-block state must not leak across IndirectJump programs");

    let intra_block = program(&[
        vec![0xBF82_0000],                                 // s_branch +0
        s("s_or_b32", 15, Arg::S(15), Arg::Lit(0x3000_0000)),
        s("s_and_b32", 13, Arg::S(13), Arg::Lit(0xc000_ffff)),
        vec![0xE030_1000, 0x8003_0400],                    // buffer_load_dword v4, v0, s[12:15], 0 offen
        vec![0xBE80_2004],                                 // s_setpc_b64 s[4:5]
    ]);
    let cfg = super::cfg::Cfg::build(&intra_block, false, 0).unwrap();
    let known = super::buffer_modes::analyze(&cfg, false);
    assert_eq!(known.len(), 1);
    let m = *known.values().next().unwrap();
    assert_eq!((m.oob_select, m.stride), (Some(3), Some(0)));
}

#[test]
fn vgpr_liveness_tracks_saved_exec_and_preserves_conditional_carry() {
    use Arg::{Code, S, V};
    let op = |name, dst, src: &[Arg]| assemble(name, dst, src, Mods::default()).unwrap();

    // Loop body:
    //   v2 = v0 + v1         (written under loop EXEC -> DEAD at loop entry even across if/else)
    //   s_and_saveexec s8, s4
    //   v3 = v0              (written ONLY inside `if`, read AFTER restore -> LIVE at loop entry!)
    //   s_mov exec_lo, s8
    //   v4 = v2 + v3         (reads v2 written before if/else, and v3 conditionally updated inside if)
    //   s_add_u32 s5, s5, 1
    //   s_cmp_lt_u32 s5, 4
    //   s_cbranch_scc1 header
    let mut words = Vec::new();
    words.extend(op("v_add_f32", Some(V(2)), &[V(0), V(1)]));
    words.extend(op("s_and_saveexec_b32", Some(S(8)), &[S(4)]));
    words.extend(op("v_mov_b32", Some(V(3)), &[V(0)]));
    words.extend(op("s_mov_b32", Some(S(126)), &[S(8)]));
    words.extend(op("v_add_f32", Some(V(4)), &[V(2), V(3)]));
    words.extend(op("s_add_u32", Some(S(5)), &[S(5), Code(129)]));
    words.extend(op("s_cmp_lt_u32", None, &[S(5), Code(132)]));
    let back = -(words.len() as i32 + 1);
    words.push(0xBF85_0000 | (back as u16 as u32));
    words.push(S_ENDPGM);
    let code = words_to_bytes(&words);

    let cfg = super::cfg::Cfg::build(&code, false, 0).unwrap();
    let no_rq = super::rayquery::Plan::default();
    let exec_in = super::execflow::analyze(&cfg, false, false, false, &no_rq);
    let live = super::execflow::vgpr_live_in(&cfg, &exec_in, false, false, &no_rq);
    assert!(live[0].contains(0), "v0 is live-in");
    assert!(live[0].contains(1), "v1 is live-in");
    assert!(!live[0].contains(2), "v2 is overwritten before if/else under the restored EXEC -> dead");
    assert!(live[0].contains(3), "v3 is written only inside narrowed EXEC and read after restore -> MUST stay live");
    assert!(!live[0].contains(4), "v4 is written and never read -> dead");

    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        workgroup_size: [32, 1, 1],
        strip_custom_ext_for_validation: true,
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
}

#[test]
fn indexed_abi_layout_and_handle_encoding() {
    use super::indexed_abi::*;

    assert_eq!(BINDING_GLOBALS, 0);
    assert_eq!(BINDING_SAMPLERS, 1);
    assert_eq!(sampled_binding(NUM_F32, SDIM_2D), 3);
    assert_eq!(sampled_binding(NUM_COUNT - 1, SDIM_COUNT - 1), BINDING_STORAGE_BASE - 1);
    assert_eq!(storage_binding(UFAM_COUNT - 1, UDIM_COUNT - 1), TOTAL_BINDINGS - 1);
    assert_eq!(total_sampled_image_descriptors(), 786_432);
    assert_eq!(sampled_binding_capacity(NUM_F32, SDIM_2D), MAX_SAMPLED_IMAGES);

    let h = encode_image_handle(SDIM_CUBE_ARRAY, NUM_U32, true, true, 11, 22, 33);
    assert_eq!(h[0] >> 16, IMG_MAGIC_HI);
    assert_eq!(h[0] & 0xF, SDIM_CUBE_ARRAY);
    assert_eq!((h[0] >> 4) & 3, NUM_U32);
    assert_ne!(h[0] & IMG_FLAG_IS_UAV, 0);
    assert_ne!(h[0] & IMG_FLAG_IS_CUBE_ARRAY, 0);
    assert_ne!(h[0] & IMG_FLAG_IS_R32_ATOMIC, 0);
    assert_eq!([h[1], h[2], h[3]], [11, 22, 33]);

    let s = encode_sampler_handle(7);
    assert_eq!(s, [SAMP_MAGIC, 7, 0, 0]);
    let lod = sampler_lod_words_from_ssharp([0, 0x0000_0F00, 0x0800_0100, 0]);
    assert_eq!(lod[0] & 0xFFF, 0xF00);
    assert_eq!((lod[0] >> 12) & 0xFFF, 0);
    assert_eq!(lod[1], 0x100);
    let s_lod = encode_sampler_handle_lod(9, lod);
    assert_eq!(s_lod, [SAMP_MAGIC, 9, lod[0], lod[1]]);

    // Unnormalized S# (word 0 bit 15) sets bit 31 and zeroes LOD fields.
    let unnorm = sampler_lod_words_from_ssharp([1 << 15, 0x00FF_0010, 0x0800_0020, 0]);
    assert_eq!(unnorm, [0, 1 << 31]);

    assert_eq!(dxgi_numeric_class(28), NUM_F32); // R8G8B8A8_UNORM
    assert_eq!(dxgi_numeric_class(42), NUM_U32); // R32_UINT
    assert_eq!(dxgi_numeric_class(43), NUM_I32); // R32_SINT
    assert_eq!(view_type_to_sdim(1, true), SDIM_2DMS);
    assert_eq!(sdim_to_udim(SDIM_CUBE_ARRAY), UDIM_2D_ARRAY);
    assert_eq!(gfx10_dim_to_sdim(3, true), SDIM_CUBE_ARRAY);
    assert_eq!(gfx10_dim_to_sdim(3, false), SDIM_CUBE);

    let k1 = code_table_key(&[1, 2, 3, 4]);
    let k2 = code_table_key(&[1, 2, 3, 5]);
    assert_ne!(k1, 0);
    assert_ne!(k1, k2);
}

fn indexed_literal_image(ssharp: [u32; 4], mimg: u32) -> super::CompiledShader {
    let options = ShaderOptions {
        stage: ShaderStage::Pixel,
        target: Target {
            descriptors: super::Descriptors::Indexed,
            ..Target::default()
        },
        ..ShaderOptions::default()
    };
    let mut words = Vec::new();
    for (reg, word) in ssharp.into_iter().enumerate() {
        words.extend([0xBE90_03FF + ((reg as u32) << 16), word]);
    }
    words.extend([mimg, 0x0082_0004, S_ENDPGM]);
    let compiled = translate_gfx10_to_spirv(&words_to_bytes(&words), &options).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    compiled
}

#[test]
fn indexed_unnormalized_literals_sample_at_level_zero() {
    let ssharp = [0x0000_B092, 0x00C0_0000, 0x1850_0000, 0];
    for (mimg, compare) in [(0xF080_0108, false), (0xF0A0_0108, true)] {
        let compiled = indexed_literal_image(ssharp, mimg);
        let insts = spirv_insts(&compiled.words);
        let (opcode, operand) = if compare {
            (OP_IMAGE_SAMPLE_DREF_EXPLICIT_LOD, 5)
        } else {
            (OP_IMAGE_SAMPLE_EXPLICIT_LOD, 4)
        };
        let (_, sample) = insts
            .iter()
            .find(|(op, _)| *op == opcode)
            .expect("an explicit-LOD sample for the unnormalized literal");
        assert_eq!(sample[operand], IMG_OP_LOD);
        assert!(
            insts
                .iter()
                .any(|(op, args)| *op == OP_CONSTANT && args[1..] == [sample[operand + 1], 0])
        );
        assert!(insts.iter().any(|(op, _)| *op == OP_IMAGE_QUERY_SIZE_LOD));
        let normalized = [ssharp[0] & !(1 << 15), 0, ssharp[2], 0];
        assert_eq!(compiled.literal_samplers.len(), 1);
        assert_eq!(compiled.literal_samplers[0].ssharp, normalized);
        assert_eq!(compiled.literal_samplers[0].compare, compare);
        assert!(!insts.iter().any(|(op, _)| *op == OP_IMAGE_QUERY_LEVELS));
    }
}

#[test]
fn indexed_unnormalized_literals_clear_anisotropy_ratio() {
    // FORCE_UNNORMALIZED (bit 15), MAX_ANISO_RATIO = 2 (4:1, bits 11:9), aniso bilinear filters
    let ssharp = [0x0000_B492, 0x00C0_0000, 0x1FF0_0100, 0];
    let compiled = indexed_literal_image(ssharp, 0xF080_0108);
    assert_eq!(compiled.literal_samplers.len(), 1);
    assert_eq!(
        compiled.literal_samplers[0].ssharp,
        [ssharp[0] & !((1 << 15) | (0x7 << 9)), 0, ssharp[2] & !0x3FFF, 0]
    );
}

#[test]
fn indexed_unnormalized_literals_normalize_offsets_gradients_and_array_coords() {
    let ssharp = [0x0000_8092, 0x00C0_0000, 0x1850_0100, 0];
    let normalized = [ssharp[0] & !(1 << 15), 0, ssharp[2] & !0x3FFF, 0];
    for (mimg, divides, expected_operand) in [
        (0xF088_0108, 6, IMG_OP_GRAD), // sample_d: XY and two XY gradients
        (0xF0C0_0108, 4, IMG_OP_LOD),  // sample_o: XY and dynamic XY offset
        (0xF080_0128, 2, IMG_OP_LOD),  // 2D array: XY, leaving the layer alone
    ] {
        let compiled = indexed_literal_image(ssharp, mimg);
        assert_eq!(compiled.literal_samplers.len(), 1);
        assert_eq!(compiled.literal_samplers[0].ssharp, normalized);
        let insts = spirv_insts(&compiled.words);
        let (_, sample) = insts
            .iter()
            .find(|(op, _)| *op == OP_IMAGE_SAMPLE_EXPLICIT_LOD)
            .unwrap();
        assert_eq!(sample[4], expected_operand);
        assert_eq!(
            insts
                .iter()
                .filter(|(op, _)| *op == OP_IMAGE_QUERY_SIZE_LOD)
                .count(),
            1
        );
        assert_eq!(
            insts.iter().filter(|(op, _)| *op == OP_F_DIV).count(),
            divides
        );
    }
}

#[test]
fn indexed_unnormalized_repeat_uses_one_sampler_for_any_view_level_count() {
    let compiled = indexed_literal_image([1 << 15, 0, 0, 0], 0xF080_0108);
    assert_eq!(compiled.literal_samplers.len(), 1);
    assert_eq!(compiled.literal_samplers[0].ssharp, [0; 4]);
    assert!(!compiled.literal_samplers[0].compare);
    let insts = spirv_insts(&compiled.words);
    assert!(!insts.iter().any(|(op, _)| *op == OP_IMAGE_QUERY_LEVELS));
    assert_eq!(insts.iter().filter(|(op, _)| *op == OP_F_DIV).count(), 2);
}

#[test]
fn indexed_unnormalized_array_lod_query_uses_normalized_xy() {
    let ssharp = [0x8000, 0x00C0_0040, 0x1850_0100, 0];
    let compiled = indexed_literal_image(ssharp, 0xF180_0328);
    assert_eq!(compiled.literal_samplers.len(), 1);
    assert_eq!(compiled.literal_samplers[0].ssharp, [0, 0, 0x1850_0000, 0]);
    assert!(!compiled.literal_samplers[0].compare);
    let insts = spirv_insts(&compiled.words);
    let query = insts.iter().find(|(op, _)| *op == OP_IMAGE_QUERY_LOD).unwrap();
    let xy = insts
        .iter()
        .find(|(op, args)| *op == OP_COMPOSITE_CONSTRUCT && args[1] == query.1[3])
        .unwrap();
    assert_eq!(xy.1.len(), 4);
    for coord in &xy.1[2..] {
        let divide = insts
            .iter()
            .find(|(op, args)| *op == OP_F_DIV && args[1] == *coord)
            .unwrap();
        assert!(insts.iter().any(|(op, args)| {
            *op == OP_EXT_INST && args[1] == divide.1[3] && args[3] == GLSL_F_MAX
        }));
    }
    assert!(insts.iter().any(|(op, _)| *op == OP_IMAGE_QUERY_SIZE_LOD));
    assert!(!insts.iter().any(|(op, _)| *op == OP_IMAGE_QUERY_LEVELS));
}

#[test]
fn indexed_unnormalized_cube_samples_use_normalized_faces() {
    let compiled = indexed_literal_image([1 << 15, 0, 0, 0], 0xF080_0118);
    assert_eq!(compiled.literal_samplers.len(), 1);
    assert_eq!(compiled.literal_samplers[0].ssharp, [0; 4]);
    let insts = spirv_insts(&compiled.words);
    assert_eq!(
        insts.iter().filter(|(op, _)| *op == OP_IMAGE_QUERY_SIZE_LOD).count(),
        2
    );
    assert!(!insts.iter().any(|(op, _)| *op == OP_IMAGE_QUERY_LEVELS));
}

#[test]
fn indexed_normalized_literal_keeps_implicit_sampling() {
    let ssharp = [0x0000_0092, 0x00C0_0000, 0x1850_0000, 0];
    let compiled = indexed_literal_image(ssharp, 0xF080_0108);
    assert_eq!(compiled.literal_samplers.len(), 1);
    assert_eq!(compiled.literal_samplers[0].ssharp, ssharp);
    let insts = spirv_insts(&compiled.words);
    assert!(
        insts
            .iter()
            .any(|(op, _)| *op == OP_IMAGE_SAMPLE_IMPLICIT_LOD)
    );
    assert!(!insts.iter().any(|(op, _)| matches!(
        *op,
        OP_IMAGE_QUERY_LEVELS | OP_IMAGE_QUERY_SIZE_LOD | OP_F_DIV
    )));
}

#[test]
fn indexed_descriptors_sample_uav_atomic_resinfo_cube_and_literal_sampler_validates() {
    let words = [
        0xBE90_0380, // s_mov_b32 s16, 0
        0xBE91_03FF, 0x0000_0F00, // s_mov_b32 s17, 0x0000_0F00
        0xBE92_03FF, 0x0050_0000, // s_mov_b32 s18, 0x0050_0000
        0xBE93_0380, // s_mov_b32 s19, 0
        // Removing the overwritten add also removes its decoration before the sampler constant.
        0x060A_0501, 0x7E0A_0280, // v_add_f32 v5, v1, v2 then v_mov_b32 v5, 0
        0xF080_0F08, 0x0082_0004, // image_sample v[0:3], v[4:5], s[8:15], s[16:19] dim:2D
        0xF080_0F18, 0x00A2_0004, // image_sample v[0:3], v[4:6], s[8:15], s[20:23] dim:CUBE
        0xF000_0F08, 0x0002_0804, // image_load v[8:11], v[4:5], s[8:15] dim:2D
        0xF020_0F08, 0x0002_0004, // image_store v[0:3], v[4:5], s[8:15] dim:2D
        0xF048_2108, 0x0002_0004, // image_atomic_add v0, v[4:5], s[8:15] dmask:1 dim:2D glc
        0xF038_0F08, 0x0002_0004, // image_get_resinfo v[0:3], v4, s[8:15] dmask:0xf dim:2D
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);

    for stage in [ShaderStage::Compute, ShaderStage::Pixel] {
        let opts = ShaderOptions {
            stage,
            target: Target { descriptors: super::Descriptors::Indexed, ..Target::default() },
            ..ShaderOptions::default()
        };
        let mut compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert!(!compiled.uses_raw_desc);
        assert!(find_ext_inst_word_counts(&compiled.words, RADV_RAW_DESC_EXT_NAME).is_empty());
        assert_eq!(compiled.literal_samplers.len(), 1);
        assert_eq!(
            compiled.literal_samplers[0].ssharp,
            [0, 0x0000_0F00, 0x0050_0000, 0]
        );
        let patch_at = compiled.literal_samplers[0].word_offset;
        assert_eq!(compiled.words[patch_at], 0);
        compiled.words[patch_at] = 42;
        assert!(spirv_insts(&compiled.words).iter().any(|&(op, a)| op == OP_SPEC_CONSTANT && a[2] == 42));
        assert_spirv_valid(&compiled.as_bytes());
    }
}

#[test]
fn indexed_descriptors_image_get_lod_and_gather_lod_validate() {
    let lod_words = [
        0xF180_0308, 0x0082_0004,
        S_ENDPGM,
    ];
    let lod_opts = ShaderOptions {
        stage: ShaderStage::Pixel,
        wave64: false,
        target: Target { descriptors: super::Descriptors::Indexed, ..Target::default() },
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&words_to_bytes(&lod_words), &lod_opts).unwrap();
    assert!(!compiled.uses_raw_desc);
    assert_spirv_valid(&compiled.as_bytes());

    let gather_words = [
        0xBE90_0380, // s_mov_b32 s16, 0
        0xBE91_03FF, 0x0000_0F00, // s_mov_b32 s17, 0x0000_0F00
        0xBE92_03FF, 0x0050_0000, // s_mov_b32 s18, 0x0050_0000
        0xBE93_0380, // s_mov_b32 s19, 0
        0xF110_0108, 0x0082_0004, // image_gather4_l v[0:3], v[4:6], s[8:15], s[16:19] dmask:1 dim:2D
        S_ENDPGM,
    ];
    let gather_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        target: Target { descriptors: super::Descriptors::Indexed, ..Target::default() },
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&words_to_bytes(&gather_words), &gather_opts).unwrap();
    assert!(!compiled.uses_raw_desc);
    assert_eq!(compiled.literal_samplers.len(), 1);
    assert_spirv_valid(&compiled.as_bytes());
}

#[test]
fn indexed_descriptors_outlined_image_helpers_reuse_functions_and_validate() {
    // Two calls each of image_load, image_store, and image_get_resinfo with the same
    // dimension/uniformity signature must emit one reusable helper OpFunction per op kind.
    let words = [
        0xF000_0F08, 0x0002_0804, // image_load v[8:11], v[4:5], s[8:15] dim:2D
        0xF000_0F08, 0x0002_0804, // image_load v[8:11], v[4:5], s[8:15] dim:2D
        0xF020_0F08, 0x0002_0004, // image_store v[0:3], v[4:5], s[8:15] dim:2D
        0xF020_0F08, 0x0002_0004, // image_store v[0:3], v[4:5], s[8:15] dim:2D
        0xF038_0F08, 0x0002_0004, // image_get_resinfo v[0:3], v4, s[8:15] dim:2D
        0xF038_0F08, 0x0002_0004, // image_get_resinfo v[0:3], v4, s[8:15] dim:2D
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        target: Target { descriptors: super::Descriptors::Indexed, ..Target::default() },
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert!(!compiled.uses_raw_desc);
    assert_spirv_valid(&compiled.as_bytes());

    let mut fn_count = 0usize;
    let mut fn_calls = 0usize;
    let mut i = 5usize;
    while i < compiled.words.len() {
        let w = compiled.words[i];
        let wc = (w >> 16) as usize;
        let op = w & 0xFFFF;
        if op == OP_FUNCTION {
            fn_count += 1;
            assert_eq!(
                compiled.words[i + 3],
                FUNC_CONTROL_NONE,
                "outlined helper must use FUNC_CONTROL_NONE"
            );
        } else if op == OP_FUNCTION_CALL {
            fn_calls += 1;
        }
        i += wc.max(1);
    }
    assert_eq!(fn_count, 4, "expected 3 shared helpers + 1 entry point");
    assert_eq!(fn_calls, 6, "expected 2 OpFunctionCalls per outlined helper");
}

#[test]
fn indexed_descriptors_leave_raw_path_untouched() {
    let words = [
        0xBE90_0380, // s_mov_b32 s16, 0
        0xBE91_03FF, 0x0000_0F00,
        0xBE92_03FF, 0x0050_0000,
        0xBE93_0380,
        0xF080_0F08, 0x0082_0004, // image_sample v[0:3], v[4:5], s[8:15], s[16:19] dim:2D
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);

    let raw_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        target: Target::default(),
        ..ShaderOptions::default()
    };
    let raw = translate_gfx10_to_spirv(&code, &raw_opts).unwrap();
    assert!(raw.uses_raw_desc);
    assert!(!find_ext_inst_word_counts(&raw.words, RADV_RAW_DESC_EXT_NAME).is_empty());
    assert!(raw.literal_samplers.is_empty());

    let idx_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        target: Target { descriptors: super::Descriptors::Indexed, ..Target::default() },
        ..ShaderOptions::default()
    };
    let idx = translate_gfx10_to_spirv(&code, &idx_opts).unwrap();
    assert!(!idx.uses_raw_desc);
    assert!(find_ext_inst_word_counts(&idx.words, RADV_RAW_DESC_EXT_NAME).is_empty());
    assert_eq!(idx.literal_samplers.len(), 1);
    assert_spirv_valid(&idx.as_bytes());
}

fn rebased_from_arena(defs: &HashMap<u32, (u32, &[u32])>, globals: u32, id: u32, depth: u32) -> bool {
    let Some(&(op, args)) = defs.get(&id) else { return false };
    if op != OP_I_ADD || depth > 4 {
        return false;
    }
    let first = args[2];
    let arena = defs.get(&first).is_some_and(|&(op, a)| {
        op == OP_LOAD
            && defs.get(&a[2]).is_some_and(|&(op, chain)| {
                op == OP_ACCESS_CHAIN
                    && chain[2] == globals
                    && defs.get(&chain[3]).is_some_and(|&(op, c)| op == OP_CONSTANT && c[2] == 0)
            })
    });
    arena || rebased_from_arena(defs, globals, first, depth + 1)
}

#[test]
fn rebased_addresses_reach_every_title_access_through_the_arena() {
    let code = words_to_bytes(&[
        0xF408_0100, 0xFA00_0000, // s_load_dwordx4 s[4:7], s[0:1], 0
        0xF428_0202, 0xFA00_0000, // s_buffer_load_dwordx4 s[8:11], s[4:7], 0
        0xDC38_8000, 0x047D_0000, // global_load_dwordx4 v[4:7], v[0:1], off
        0xDC78_8000, 0x007D_0402, // global_store_dwordx4 v[2:3], v[4:7], off
        0xDC30_0000, 0x087D_0000, // flat_load_dword v8, v[0:1]
        0xDC70_0000, 0x007D_0802, // flat_store_dword v[2:3], v8
        S_ENDPGM,
    ]);
    // Stripped for spirv-val, and as the card gets it, where GFX10.3 would take buffer accesses
    // on the card's own descriptors (`native_buffers`), which carry unrebased title addresses.
    let rebased_pointers = |addresses, stripped: bool| {
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target { descriptors: super::Descriptors::Indexed, addresses, ..Target::default() },
            strip_custom_ext_for_validation: stripped,
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        if stripped {
            assert_spirv_valid(&compiled.as_bytes());
        } else if addresses == super::Addresses::Rebased {
            assert!(!compiled.uses_raw_desc, "rebased takes no access on the card's own descriptors");
            assert!(find_ext_inst_word_counts(&compiled.words, RADV_RAW_DESC_EXT_NAME).is_empty());
        }
        let insts = spirv_insts(&compiled.words);
        let defs: HashMap<u32, (u32, &[u32])> = insts
            .iter()
            .filter(|(op, a)| a.len() >= 2 && matches!(*op, OP_I_ADD | OP_LOAD | OP_ACCESS_CHAIN | OP_CONSTANT))
            .map(|&(op, a)| (a[1], (op, a)))
            .collect();
        let decorated = |dec: u32, value: u32| -> BTreeSet<u32> {
            insts.iter().filter(|(op, a)| *op == OP_DECORATE && a.len() == 3 && a[1] == dec && a[2] == value).map(|(_, a)| a[0]).collect()
        };
        let globals = decorated(DEC_DESCRIPTOR_SET, 0).intersection(&decorated(DEC_BINDING, 0)).next().copied();
        let pointers: Vec<u32> =
            insts.iter().filter(|(op, a)| *op == OP_CONVERT_U_TO_PTR && a.len() >= 3).map(|(_, a)| a[2]).collect();
        let rebased = globals.map_or(0, |g| pointers.iter().filter(|&&at| rebased_from_arena(&defs, g, at, 0)).count());
        (pointers.len(), rebased)
    };
    for stripped in [true, false] {
        let (pointers, rebased) = rebased_pointers(super::Addresses::Rebased, stripped);
        assert!(pointers >= 6, "stripped={stripped}: the six accesses make pointers: {pointers}");
        assert_eq!(rebased, pointers, "stripped={stripped}: every pointer to title memory starts at the arena");
        let (_, rebased) = rebased_pointers(super::Addresses::Identity, stripped);
        assert_eq!(rebased, 0, "stripped={stripped}: natively no pointer is rebased");
    }
}

fn spirv_has_exec_mode(words: &[u32], mode: u32) -> bool {
    let mut i = 5;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = words[i] & 0xFFFF;
        if wc == 0 || i + wc > words.len() {
            break;
        }
        if op == OP_EXECUTION_MODE && wc >= 3 && words[i + 2] == mode {
            return true;
        }
        i += wc;
    }
    false
}

#[test]
fn coherent_global_mem_and_lds_validate_across_targets() {
    let words = [
        0xF404_0100, 0xFA00_0000, // s_load_dwordx2 s[4:5], s[0:1], 0
        0x7E02_0204,              // v_mov_b32 v1, s4
        0x7E04_0205,              // v_mov_b32 v2, s5
        0xDC31_8000, 0x037D_0001, // global_load_dword v3, v[1:2], off glc
        0xD834_0000, 0x0000_0300, // ds_write_b32 v0, v3
        0xBF8A_0000,              // s_barrier
        0xD8D8_0000, 0x0400_0000, // ds_read_b32 v4, v0
        0xDC71_8000, 0x007D_0401, // global_store_dword v[1:2], v4, off glc
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    for target in [
        Target::default(),
        Target {
            descriptors: super::Descriptors::Indexed,
            addresses: super::Addresses::Rebased,
            wave64: super::Wave64::Paired,
            ..Target::default()
        },
    ] {
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [64, 1, 1],
            lds_bytes: 32_768,
            target,
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert_eq!(compiled.lds_dwords, 32_768 / 4, "{target:?}");
        assert_spirv_valid(&compiled.as_bytes());
    }
}

#[test]
fn multi_mode_barycentrics_deduplicates_builtin_and_validates() {
    // Pixel shader reading persp_sample (v[0:1]), persp_center (v[2:3]), persp_centroid (v[4:5]),
    // and ancillary/SampleId (v6) simultaneously.
    let words = [
        0x0400_0500, // v_add_f32 v0, v0, v2
        0x0400_0900, // v_add_f32 v0, v0, v4
        0x3600_0D00, // v_or_b32  v0, v0, v6
        S_ENDPGM,
    ];
    let code = words_to_bytes(&words);
    for target in [
        Target::default(),
        Target {
            descriptors: super::Descriptors::Indexed,
            addresses: super::Addresses::Rebased,
            ..Target::default()
        },
    ] {
        let opts = ShaderOptions {
            stage: ShaderStage::Pixel,
            wave64: false,
            ps_input_addr: (1 << 0) | (1 << 1) | (1 << 2) | (1 << 13),
            target,
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        let builtins = |builtin: u32| {
            spirv_insts(&compiled.words)
                .iter()
                .filter(|(op, a)| *op == OP_DECORATE && a.len() >= 3 && a[1] == DEC_BUILTIN && a[2] == builtin)
                .count()
        };
        assert_eq!(builtins(BUILTIN_BARY_COORD_KHR), 1, "{target:?}");
        assert_eq!(builtins(BUILTIN_BARY_COORD_NO_PERSP_KHR), 0, "{target:?}");
        assert_eq!(builtins(BUILTIN_SAMPLE_ID), 1, "{target:?}");
        assert_spirv_valid(&compiled.as_bytes());
    }
}

/// Where the quad mask is a word every pixel stage reads, it demotes the hidden pixels and leaves the
/// console's depth-before-shader as it is, so an unmasked draw tests depth as the console does.
#[test]
fn pixel_depth_before_shader_emits_early_fragment_tests() {
    let words = [0xF800_080F, 0x0302_0100, S_ENDPGM];
    let code = words_to_bytes(&words);
    for target in [
        Target::default(),
        Target {
            descriptors: super::Descriptors::Indexed,
            addresses: super::Addresses::Rebased,
            ..Target::default()
        },
        Target { quad_mask_word: true, ..Target::default() },
    ] {
        let without = translate_gfx10_to_spirv(
            &code,
            &ShaderOptions {
                stage: ShaderStage::Pixel,
                wave64: false,
                db_shader_control: 0x0010,
                target,
                ..ShaderOptions::default()
            },
        )
        .unwrap();
        assert!(!spirv_has_exec_mode(&without.words, EXEC_MODE_EARLY_FRAGMENT_TESTS));
        assert_spirv_valid(&without.as_bytes());

        let with = translate_gfx10_to_spirv(
            &code,
            &ShaderOptions {
                stage: ShaderStage::Pixel,
                wave64: false,
                db_shader_control: 0x1010, // bit 12 = DEPTH_BEFORE_SHADER
                target,
                ..ShaderOptions::default()
            },
        )
        .unwrap();
        assert!(spirv_has_exec_mode(&with.words, EXEC_MODE_EARLY_FRAGMENT_TESTS));
        assert_spirv_valid(&with.as_bytes());
        for compiled in [&without, &with] {
            let demotes = spirv_insts(&compiled.words).iter().any(|(op, _)| *op == OP_DEMOTE_TO_HELPER_INVOCATION);
            assert_eq!(demotes, target.quad_mask_word, "{target:?}");
        }
    }
}

#[test]
fn u14_stencil_export_fact_controls_frag_stencil_ref_ext() {
    use super::ops::*;
    // Pixel shader: exp mrtz v0, v1, off, off done (en=0b0011 -> depth in v0, stencil in v1).
    let exp_mrtz_w0 = (0x3Eu32 << 26) | (1u32 << 11) | (8u32 << 4) | 0b0011;
    let exp_mrtz_w1 = 1u32 << 8;
    let code = words_to_bytes(&[exp_mrtz_w0, exp_mrtz_w1, S_ENDPGM]);

    let has_cap = |words: &[u32], cap: u32| {
        spirv_ops(words).any(|(op, ops)| op == OP_CAPABILITY && ops == [cap])
    };
    let has_builtin = |words: &[u32], bi: u32| {
        spirv_ops(words)
            .any(|(op, ops)| op == OP_DECORATE && ops.len() >= 3 && ops[1] == DEC_BUILTIN && ops[2] == bi)
    };

    let default_opts = ShaderOptions {
        stage: ShaderStage::Pixel,
        wave64: false,
        strip_custom_ext_for_validation: true,
        ..ShaderOptions::default()
    };
    let on = translate_gfx10_to_spirv(&code, &default_opts).unwrap();
    assert!(has_cap(&on.words, CAP_STENCIL_EXPORT_EXT));
    assert!(has_builtin(&on.words, BUILTIN_FRAG_STENCIL_REF_EXT));
    assert_spirv_valid(&on.as_bytes());

    let off_opts = ShaderOptions {
        target: Target { stencil_export: false, ..Target::default() },
        ..default_opts
    };
    let off = translate_gfx10_to_spirv(&code, &off_opts).unwrap();
    assert!(!has_cap(&off.words, CAP_STENCIL_EXPORT_EXT));
    assert!(!has_builtin(&off.words, BUILTIN_FRAG_STENCIL_REF_EXT));
    assert_spirv_valid(&off.as_bytes());
}

#[test]
fn u14_lds_limits_fact_caps_workgroup_shared_memory_per_stage() {
    use super::LdsLimits;
    use super::ops::*;

    let code = words_to_bytes(&[0xD8D8_0000, 0x0000_0001, S_ENDPGM]);

    let max_workgroup_array_len = |words: &[u32]| -> u32 {
        let mut const_u32 = HashMap::new();
        let mut arr_len = HashMap::new();
        let mut ptr_elem = HashMap::new();
        let mut best = 0u32;
        for (op, ops) in spirv_ops(words) {
            match op {
                OP_CONSTANT if ops.len() >= 3 => {
                    const_u32.insert(ops[1], ops[2]);
                }
                OP_TYPE_ARRAY if ops.len() >= 3 => {
                    if let Some(&n) = const_u32.get(&ops[2]) {
                        arr_len.insert(ops[0], n);
                    }
                }
                OP_TYPE_POINTER if ops.len() >= 3 && ops[1] == SC_WORKGROUP => {
                    ptr_elem.insert(ops[0], ops[2]);
                }
                OP_VARIABLE if ops.len() >= 3 && ops[2] == SC_WORKGROUP => {
                    if let Some(&ty) = ptr_elem.get(&ops[0])
                        && let Some(&n) = arr_len.get(&ty)
                    {
                        best = best.max(n);
                    }
                }
                _ => {}
            }
        }
        best
    };

    let cs_default = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            lds_bytes: 65_536,
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_eq!(max_workgroup_array_len(&cs_default.words), 65_536 / 4);
    assert_spirv_valid(&cs_default.as_bytes());

    let cs_capped = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            lds_bytes: 65_536,
            target: Target {
                lds_limits: LdsLimits { compute: 49_152, ..LdsLimits::DEFAULT },
                ..Target::default()
            },
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_eq!(max_workgroup_array_len(&cs_capped.words), 49_152 / 4);
    assert_spirv_valid(&cs_capped.as_bytes());

    let mesh_capped = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Mesh,
            wave64: false,
            workgroup_size: [32, 1, 1],
            lds_bytes: 28_672,
            target: Target {
                lds_limits: LdsLimits { mesh: 16_384, ..LdsLimits::DEFAULT },
                ..Target::default()
            },
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_eq!(max_workgroup_array_len(&mesh_capped.words), 16_384 / 4);
    assert_spirv_valid(&mesh_capped.as_bytes());

    let task_capped = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Amplification,
            wave64: false,
            workgroup_size: [32, 1, 1],
            lds_bytes: 65_536,
            payload_bytes: 256,
            target: Target {
                lds_limits: LdsLimits { task: 32_768, ..LdsLimits::DEFAULT },
                ..Target::default()
            },
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert!(max_workgroup_array_len(&task_capped.words) < 32_768 / 4);
    assert_spirv_valid(&task_capped.as_bytes());
}

#[test]
fn u14_uniform_mesh_outputs_fact_emits_entry_alloc_and_cull_loop() {
    use super::ops::*;
    let code = words_to_bytes(&[
        0xBF00_8000, // s_cmp_eq_u32 s0, 0
        0xBF85_0001, // s_cbranch_scc1 +1
        0xBF90_0009, // s_sendmsg 9 (GS_ALLOC_REQ)
        S_ENDPGM,
    ]);
    let base_opts = ShaderOptions {
        stage: ShaderStage::Mesh,
        wave64: false,
        workgroup_size: [32, 1, 1],
        mesh_max_vertices: 64,
        mesh_max_primitives: 32,
        strip_custom_ext_for_validation: true,
        ..ShaderOptions::default()
    };

    let lazy = translate_gfx10_to_spirv(&code, &base_opts).unwrap();
    assert_eq!(count_op(&lazy.words, OP_SET_MESH_OUTPUTS_EXT), 1);
    assert_eq!(count_op(&lazy.words, OP_LOOP_MERGE), 0);

    let uniform = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            target: Target { uniform_mesh_outputs: true, ..Target::default() },
            ..base_opts.clone()
        },
    )
    .unwrap();
    // Emitted once uniformly at entry (not duplicated at s_sendmsg), with default-cull loop + barrier.
    assert_eq!(count_op(&uniform.words, OP_SET_MESH_OUTPUTS_EXT), 1);
    assert_eq!(count_op(&uniform.words, OP_LOOP_MERGE), 1);
    assert!(count_op(&uniform.words, OP_CONTROL_BARRIER) >= 1);
    assert_spirv_valid(&uniform.as_bytes());

    // Two-path non-NGG Mesh shader with early-out `s_sendmsg 9; s_endpgm` and fallthrough
    // `s_sendmsg 9; s_endpgm`: default target (`uniform_mesh_outputs: false`) must still emit
    // both `OpSetMeshOutputsEXT` sites, while `uniform_mesh_outputs: true` emits only the entry one.
    let two_path = words_to_bytes(&[
        0xBF00_8000, // s_cmp_eq_u32 s0, 0
        0xBF85_0002, // s_cbranch_scc1 +2
        0xBF90_0009, // s_sendmsg 9 (GS_ALLOC_REQ)
        S_ENDPGM,
        0xBF90_0009, // s_sendmsg 9 (GS_ALLOC_REQ)
        S_ENDPGM,
    ]);
    let two_default = translate_gfx10_to_spirv(&two_path, &base_opts).unwrap();
    assert_eq!(count_op(&two_default.words, OP_SET_MESH_OUTPUTS_EXT), 2);
    assert_spirv_valid(&two_default.as_bytes());

    let two_uniform = translate_gfx10_to_spirv(
        &two_path,
        &ShaderOptions {
            target: Target { uniform_mesh_outputs: true, ..Target::default() },
            ..base_opts
        },
    )
    .unwrap();
    assert_eq!(count_op(&two_uniform.words, OP_SET_MESH_OUTPUTS_EXT), 1);
    assert_spirv_valid(&two_uniform.as_bytes());
}

#[test]
fn u14_guarded_lane_shuffle_fact_guards_readlane_with_ballot() {
    use crate::harness::asm::{Arg, Mods, assemble, program};
    use super::ops::*;

    let code = program(&[
        assemble("v_readlane_b32", Some(Arg::S(0)), &[Arg::V(0), Arg::S(1)], Mods::default())
            .unwrap(),
    ]);

    for wave64 in [false, true] {
        let base_opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64,
            workgroup_size: [if wave64 { 64 } else { 32 }, 1, 1],
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        };
        let direct = translate_gfx10_to_spirv(&code, &base_opts).unwrap();
        assert_eq!(count_op(&direct.words, OP_GROUP_NON_UNIFORM_SHUFFLE), 1);
        assert_spirv_valid(&direct.as_bytes());

        let guarded = translate_gfx10_to_spirv(
            &code,
            &ShaderOptions {
                target: Target { guarded_lane_shuffle: true, ..Target::default() },
                ..base_opts
            },
        )
        .unwrap();
        assert_eq!(count_op(&guarded.words, OP_GROUP_NON_UNIFORM_SHUFFLE), 1);
        assert_eq!(
            count_op(&guarded.words, OP_GROUP_NON_UNIFORM_BALLOT),
            count_op(&direct.words, OP_GROUP_NON_UNIFORM_BALLOT) + 1
        );
        assert_spirv_valid(&guarded.as_bytes());
    }
}

#[test]
fn u14_widen_rcp_f16_fact_selects_f16_or_f32_division() {
    use crate::harness::asm::{Arg, Mods, assemble, program};
    use super::ops::*;

    let code = program(&[
        assemble("v_rcp_f16", Some(Arg::V(0)), &[Arg::V(1)], Mods::default()).unwrap(),
    ]);
    let base_opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        strip_custom_ext_for_validation: true,
        ..ShaderOptions::default()
    };

    let fdiv_widths = |words: &[u32]| -> Vec<u32> {
        let mut float_width = HashMap::new();
        let mut out = Vec::new();
        for (op, ops) in spirv_ops(words) {
            if op == OP_TYPE_FLOAT && ops.len() >= 2 {
                float_width.insert(ops[0], ops[1]);
            } else if op == OP_F_DIV
                && !ops.is_empty()
                && let Some(&w) = float_width.get(&ops[0])
            {
                out.push(w);
            }
        }
        out
    };

    let native = translate_gfx10_to_spirv(&code, &base_opts).unwrap();
    assert_eq!(fdiv_widths(&native.words), vec![16]);
    assert_spirv_valid(&native.as_bytes());

    let widened = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            target: Target { widen_rcp_f16: true, ..Target::default() },
            ..base_opts
        },
    )
    .unwrap();
    assert_eq!(fdiv_widths(&widened.words), vec![32]);
    assert_spirv_valid(&widened.as_bytes());
}

#[test]
fn nvidia_shapes_reload_after_a_relative_vgpr_write_and_hoist_the_position_export() {
    use crate::harness::asm::{Arg, Mods, assemble, program};
    use super::ops::*;

    let op = |name, dst, src: &[Arg]| assemble(name, dst, src, Mods::default()).unwrap();
    // Relative VGPR write (`v_movreld_b32`) inside a conditional branch must invalidate the
    // dominator cache at the merge so subsequent reads reload from the VGPR array rather than
    // reusing the pre-branch constant `1.0` (`0x3f800000`).
    let mut rel_words = Vec::new();
    rel_words.extend(op("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit(0x3F80_0000)]));
    rel_words.push(0xBF00_8000); // s_cmp_eq_u32 s0, 0
    rel_words.push(0xBF85_0002); // s_cbranch_scc1 +2
    rel_words.push(0xBEFC_0380); // s_mov_b32 m0, 0
    rel_words.push(0x7E02_8502); // v_movreld_b32 v1, v2
    rel_words.extend(op("v_add_f32", Some(Arg::V(3)), &[Arg::V(1), Arg::V(1)]));
    rel_words.push(S_ENDPGM);
    let rel_code = words_to_bytes(&rel_words);
    {
        let rel_spv = translate_gfx10_to_spirv(
            &rel_code,
            &ShaderOptions {
                stage: ShaderStage::Compute,
                wave64: false,
                workgroup_size: [32, 1, 1],
                target: Target { nvidia_shapes: true, ..Target::default() },
                strip_custom_ext_for_validation: true,
                ..ShaderOptions::default()
            },
        )
        .unwrap();
        assert_spirv_valid(&rel_spv.as_bytes());
        let mut def_op: HashMap<u32, (u32, Vec<u32>)> = HashMap::new();
        let mut fadd_operands = None;
        for (opcode, ops) in spirv_ops(&rel_spv.words) {
            if matches!(opcode, OP_LOAD | OP_BITCAST | OP_CONSTANT) && ops.len() >= 2 {
                def_op.insert(ops[1], (opcode, ops.to_vec()));
            }
            if opcode == OP_F_ADD && ops.len() >= 4 {
                fadd_operands = Some((ops[2], ops[3]));
            }
        }
        let (lhs, rhs) = fadd_operands.expect("expected OpFAdd for v_add_f32 v3, v1, v1");
        for operand in [lhs, rhs] {
            let (opc, ops) = def_op.get(&operand).expect("operand should be defined");
            let src_op = if *opc == OP_BITCAST {
                def_op.get(&ops[2]).map(|(o, _)| *o)
            } else {
                Some(*opc)
            };
            assert_eq!(
                src_op,
                Some(OP_LOAD),
                "post-merge v1 read must reload from VGPR storage after v_movreld_b32, not reuse constant"
            );
        }
    }

    let vs_code = program(&[
        op("v_mov_b32", Some(Arg::V(0)), &[Arg::Lit(0x3F80_0000)]),
        op("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit(0x3F80_0000)]),
        op("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x3F80_0000)]),
        op("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit(0x3F80_0000)]),
        op("v_add_f32", Some(Arg::V(4)), &[Arg::V(0), Arg::V(1)]),
        vec![(0x3Eu32 << 26) | (1u32 << 11) | (12u32 << 4) | 0xF, (3 << 24) | (2 << 16) | (1 << 8)], // exp pos0 v0..v3 done
    ]);
    let pos_store_before_fadd = |spv: &[u32]| -> bool {
        let pos_var = spirv_ops(spv)
            .find_map(|(op, ops)| {
                (op == OP_DECORATE && ops.len() >= 3 && ops[1] == DEC_BUILTIN && ops[2] == BUILTIN_POSITION)
                    .then_some(ops[0])
            })
            .expect("Position output var");
        let mut pos_store_idx = None;
        let mut fadd_idx = None;
        for (idx, (op, ops)) in spirv_ops(spv).enumerate() {
            if op == OP_STORE && !ops.is_empty() && ops[0] == pos_var {
                pos_store_idx.get_or_insert(idx);
            }
            if op == OP_F_ADD {
                fadd_idx.get_or_insert(idx);
            }
        }
        pos_store_idx.expect("Position OpStore") < fadd_idx.expect("OpFAdd")
    };
    let vs_unshaped = translate_gfx10_to_spirv(
        &vs_code,
        &ShaderOptions {
            stage: ShaderStage::Vertex,
            wave64: false,
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert!(!pos_store_before_fadd(&vs_unshaped.words));
    assert_spirv_valid(&vs_unshaped.as_bytes());

    // NVIDIA's shapes hoist the position export.
    let vs_shaped = translate_gfx10_to_spirv(
        &vs_code,
        &ShaderOptions {
            stage: ShaderStage::Vertex,
            wave64: false,
            target: Target { nvidia_shapes: true, ..Target::default() },
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert!(pos_store_before_fadd(&vs_shaped.words));
    assert_spirv_valid(&vs_shaped.as_bytes());
}

/// A native `s_buffer_load_dword*` with a register `soff` reads what `gfx10::exec` reads at the
/// ends of the offset space: either side of 2 GiB, at the top of 32 bits (no sum wraps into the
/// buffer), and past 4 GiB in a strided V# whose limit is that large. That the console does the
/// same there is not proven.
#[test]
fn dynamic_soff_s_buffer_load_matches_gfx10_exec_at_the_offset_space_ends() {
    use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};

    const BASE: u64 = 0x5_0000_0000;
    const OUT: u64 = 0x2_0000_0000;

    struct Marks(HashMap<u64, u32>);
    impl Host for Marks {
        fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
            let Some(off) = addr.checked_sub(BASE) else { return false };
            let mark = 0xC000_0001u32.wrapping_add((off / 4) as u32);
            self.0.insert(addr, mark);
            out.copy_from_slice(&mark.to_le_bytes());
            true
        }
    }

    // (opcode, dwords, immediate); s4 is the register offset, s[0:3] the V#.
    let rebased = Target { descriptors: super::Descriptors::Indexed, addresses: super::Addresses::Rebased, ..Target::default() };
    for (target, op, dwords, imm) in [Target::default(), rebased].into_iter().flat_map(|t| {
        [(8u32, 1u32, 0x20u32), (9, 2, 0), (10, 4, 0x10), (11, 8, 0), (12, 16, 0x40), (12, 16, 0x00FF_FFC0)].map(|(op, dwords, imm)| (t, op, dwords, imm))
    }) {
        let mut insns = vec![vec![0xF400_0000 | (op << 18) | (20 << 6), (4 << 25) | imm]];
        let prefix = program(&insns);
        insns.push(assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap());
        insns.push(assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap());
        for k in 0..dwords {
            insns.push(assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(20 + k as u16)], Mods::default()).unwrap());
            insns.push(vec![0xDC70_8000 | (4 * k), 0x007D_0402]);
        }
        let full = program(&insns);
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            user_sgpr_count: 8,
            target,
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&full, &opts).unwrap();
        let valid = translate_gfx10_to_spirv(&full, &ShaderOptions { strip_custom_ext_for_validation: true, ..opts }).unwrap();
        assert_spirv_valid(&valid.as_bytes());
        let prog = Program::new(&prefix, false).unwrap();

        for (stride, records) in [
            (0u32, 64u32),
            (0, 0x8000_0008),
            (0, 0xFFFF_FFF0),
            (0, u32::MAX),
            (16, 0x1000_0000), // 4 GiB exactly
            (16, 0x1000_0002), // 4 GiB + 32
            (16, 0x4000_0000), // 16 GiB
        ] {
            for soff in [0u32, 0x24, 0x31, 0x7FFF_FFF0, 0x7FFF_FFFF, 0x8000_0000, 0x8000_0004, 0xFEFF_FFF0, 0xFFFF_FFC0, 0xFFFF_FFF0, 0xFFFF_FFFC, u32::MAX] {
                let vsharp = [BASE as u32, (BASE >> 32) as u32 | stride << 16, records, 0];
                let mut wave = Wave::new(0);
                wave.s[usize::from(EXEC)] = u32::MAX;
                wave.s[0..4].copy_from_slice(&vsharp);
                wave.s[4] = soff;
                let mut host = Marks(HashMap::new());
                let mut cpu = Machine::new(&prog, wave, &mut host);
                cpu.run().unwrap();
                let expected: Vec<u32> = (0..dwords as usize).map(|k| cpu.wave.s[20 + k]).collect();
                let mut mem = host.0;
                if target.addresses == super::Addresses::Rebased {
                    EVAL_SPACE.set(1 << 37);
                    EVAL_LOADS.set(Some(Vec::new()));
                }
                let push = [vsharp[0], vsharp[1], vsharp[2], vsharp[3], soff, 0, 0, 0];
                eval_spirv_lane0_with_push(&compiled.words, &push, &mut mem);
                EVAL_SPACE.set(0);
                if let Some(loads) = EVAL_LOADS.take() {
                    assert!(loads.iter().all(|&(addr, _)| addr >= BASE), "unexpected scalar read: {loads:x?}");
                }
                let got: Vec<u32> = (0..u64::from(dwords)).map(|k| mem[&(OUT + 4 * k)]).collect();
                assert_eq!(got, expected, "{:?} x{dwords} imm {imm:#x}, stride {stride}, records {records:#x}, soff {soff:#x}", target.addresses);
            }
        }
    }
}

/// A title access past the arena's end reads the arena's first bytes, as one that starts past it
/// does: the last offset an access may start at depends on its size.
#[test]
fn a_global_load_past_the_arena_end_by_its_own_size_reads_the_arenas_first_bytes() {
    const OUT: u64 = 0x2_0000_0000;
    const SIZE: u64 = 0x5_0000_0000;
    let target = Target { descriptors: super::Descriptors::Indexed, addresses: super::Addresses::Rebased, ..Target::default() };
    // (load, its first word, address, expected): global_load_dword and _ushort v4, v[2:3], off
    let dword = 0xdc30_8000u32;
    let ushort = 0xdc28_8000u32;
    for (form, op, at, want) in [
        ("dword at the last dword", dword, SIZE - 4, 0xb3b2_b1b0u32),
        ("dword two bytes short of the end", dword, SIZE - 2, 0xa3a2_a1a0),
        ("ushort at the last two bytes", ushort, SIZE - 2, 0xb3b2),
        ("ushort at the last byte", ushort, SIZE - 1, 0xa1a0),
    ] {
        let insns = vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(at as u32)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((at >> 32) as u32)], Mods::default()).unwrap(),
            vec![op, 0x047d_0002],
            assemble("v_mov_b32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap(),
            vec![0xdc70_8000, 0x007d_0406],
        ];
        let opts = ShaderOptions { stage: ShaderStage::Compute, wave64: false, workgroup_size: [32, 1, 1], target, ..ShaderOptions::default() };
        let compiled = translate_gfx10_to_spirv(&program(&insns), &opts).unwrap();
        let mut mem: HashMap<u64, u32> = [(0, 0xa3a2_a1a0), (SIZE - 4, 0xb3b2_b1b0), (OUT, 0)].into_iter().collect();
        EVAL_SPACE.set(SIZE);
        eval_spirv_lane0_with_push(&compiled.words, &[0; 8], &mut mem);
        EVAL_SPACE.set(0);
        assert_eq!(mem[&OUT], want, "{form}");
    }
}

#[test]
fn s_buffer_load_of_the_programs_own_code_keeps_only_the_dwords_in_the_buffer() {
    use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};

    const OUT: u64 = 0x2_0000_0000;
    const TABLE: [u32; 4] = [0x1111_1111, 0x2222_2222, 0x3333_3333, 0x4444_4444];

    // the output the stores write; every load reads the program's code
    struct Out;
    impl Host for Out {
        fn read(&mut self, _: u64, out: &mut [u8]) -> bool {
            out.fill(0);
            true
        }
    }

    // The buffer is the table after s_endpgm, whole or cut short; the load reads all four dwords.
    for records in [16u32, 12, 8, 4] {
        let mut insns = vec![
            vec![0xBE80_1F00],             // s_getpc_b64 s[0:1]
            vec![0x8000_FF00, 0],          // s_add_u32 s0, s0, table - 4
            vec![0x8201_8001],             // s_addc_u32 s1, s1, 0
            vec![0xBE82_03FF, records],    // s_mov_b32 s2, records
            vec![0xBE83_0380],             // s_mov_b32 s3, 0
            vec![0xF400_0000 | (10 << 18) | (20 << 6), 125 << 25], // s_buffer_load_dwordx4 s[20:23], s[0:3], 0
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(Arg::V(3)), &[Arg::Lit((OUT >> 32) as u32)], Mods::default()).unwrap(),
        ];
        for k in 0..4u32 {
            insns.push(assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(20 + k as u16)], Mods::default()).unwrap());
            insns.push(vec![0xDC70_8000 | (4 * k), 0x007D_0402]);
        }
        let mut code = program(&insns);
        insns[1][1] = code.len() as u32 - 4;
        code = program(&insns);
        code.extend(TABLE.iter().flat_map(|w| w.to_le_bytes()));
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            user_sgpr_count: 8,
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        let prog = Program::new(&code, false).unwrap();
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = u32::MAX;
        let mut host = Out;
        let mut cpu = Machine::new(&prog, wave, &mut host);
        cpu.run().unwrap();
        let expected: Vec<u32> = (0..4).map(|k| cpu.wave.s[20 + k]).collect();
        assert_eq!(&expected[..records as usize / 4], &TABLE[..records as usize / 4], "the interpreter reads the table");
        let mut mem = HashMap::new();
        eval_spirv_lane0_with_push(&compiled.words, &[0; 8], &mut mem);
        let got: Vec<u32> = (0..4).map(|k| mem[&(OUT + 4 * k)]).collect();
        assert_eq!(got, expected, "{records} bytes in the buffer");
    }
}

#[test]
fn paired_compute_flattens_local_size_and_rebuilds_invocation_id() {
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| assemble(name, dst, src, Mods::default()).unwrap();
    const OUT: u64 = 0x0400_0000;
    let mut words = Vec::new();
    words.extend(a("v_lshlrev_b32", Some(Arg::V(4)), &[Arg::Code(128 + 8), Arg::V(1)]));
    words.extend(a("v_or_b32", Some(Arg::V(3)), &[Arg::V(0), Arg::V(4)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(5)), &[Arg::Code(128 + 16), Arg::V(2)]));
    words.extend(a("v_or_b32", Some(Arg::V(3)), &[Arg::V(3), Arg::V(5)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(128 + 3), Arg::V(1)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::V(0), Arg::V(6)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(7)), &[Arg::Code(128 + 6), Arg::V(2)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(6)), &[Arg::V(6), Arg::V(7)]));
    words.extend(a("v_lshlrev_b32", Some(Arg::V(6)), &[Arg::Code(128 + 2), Arg::V(6)]));
    words.extend(a("v_add_nc_u32", Some(Arg::V(8)), &[Arg::Lit(OUT as u32), Arg::V(6)]));
    words.extend(a("v_mov_b32", Some(Arg::V(9)), &[Arg::Code(128)]));
    // global_store_dword v[8:9], v3, off (FLAT seg=2, op=0x1c, saddr=0x7d, data=v3, addr=v8)
    words.extend([0xDC70_8000, 0x007D_0308]);
    words.push(S_ENDPGM);
    let code = words_to_bytes(&words);

    let local_size_of = |spv: &[u32]| -> [u32; 3] {
        spirv_ops(spv)
            .find_map(|(op, a)| {
                (op == super::ops::OP_EXECUTION_MODE && a.len() >= 5 && a[1] == super::ops::EXEC_MODE_LOCAL_SIZE)
                    .then(|| [a[2], a[3], a[4]])
            })
            .expect("expected OpExecutionMode LocalSize")
    };
    let uses_local_id_builtin = |spv: &[u32]| -> bool {
        spirv_ops(spv).any(|(op, a)| {
            op == super::ops::OP_DECORATE
                && a.len() >= 3
                && a[1] == super::ops::DEC_BUILTIN
                && a[2] == super::ops::BUILTIN_LOCAL_INVOCATION_ID
        })
    };

    // Wave64::Paired flattens multi-dimensional compute groups to [N, 1, 1] with N % 32 == 0
    // (satisfying VUID-VkPipelineShaderStageCreateInfo-pNext-02757) and rebuilds LocalInvocationId
    // from LocalInvocationIndex.
    for (wg, wave64, expect_n) in [
        ([8, 8, 1], true, 64u32),
        ([8, 8, 1], false, 64),
        ([16, 16, 1], true, 256),
        ([4, 4, 2], false, 32),
        ([16, 1, 1], true, 64),
    ] {
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64,
            workgroup_size: wg,
            target: Target {
                wave64: super::Wave64::Paired,
                ..Target::default()
            },
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert_eq!(compiled.workgroup_size, [expect_n, 1, 1], "wg={wg:?} wave64={wave64}");
        assert_eq!(local_size_of(&compiled.words), [expect_n, 1, 1]);
        assert_eq!(expect_n % 32, 0);
        assert!(!uses_local_id_builtin(&compiled.words), "flattened wg={wg:?} should derive id from index");
        assert_spirv_valid(&compiled.as_bytes());
    }

    let aligned = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [64, 1, 1],
            target: Target {
                wave64: super::Wave64::Paired,
                ..Target::default()
            },
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_eq!(local_size_of(&aligned.words), [64, 1, 1]);
    assert!(uses_local_id_builtin(&aligned.words));
    assert_spirv_valid(&aligned.as_bytes());

    let native = translate_gfx10_to_spirv(
        &code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            workgroup_size: [8, 8, 1],
            target: Target {
                wave64: super::Wave64::Native,
                ..Target::default()
            },
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_eq!(local_size_of(&native.words), [8, 8, 1]);
    assert!(uses_local_id_builtin(&native.words));
    assert_spirv_valid(&native.as_bytes());

    for [gx, gy, gz] in [[8u32, 8, 1], [4, 4, 2]] {
        let total = gx * gy * gz;
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: false,
            workgroup_size: [gx, gy, gz],
            target: Target {
                wave64: super::Wave64::Paired,
                ..Target::default()
            },
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        let mut mem = HashMap::new();
        simt::run_workgroup(&compiled.words, total as usize, &mut mem);
        for idx in 0..total {
            let x = idx % gx;
            let y = (idx / gx) % gy;
            let z = idx / (gx * gy);
            let slot = x + (y << 3) + (z << 6);
            let expected = x | (y << 8) | (z << 16);
            assert_eq!(
                mem.get(&(OUT + 4 * u64::from(slot))),
                Some(&expected),
                "group [{gx},{gy},{gz}] idx={idx} expected ({x},{y},{z})"
            );
        }
    }
}

#[test]
fn a_valu_write_into_scalar_code_254_leaves_exec() {
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| assemble(name, dst, src, Mods::default()).unwrap();
    const OUT: u64 = 0x0400_0000;
    let cases = [
        // VOP3 v_readlane_b32 with vdst 254, reading lane 0 of v1 = 0
        ("v_readlane_b32", [0xD400_0000 | 0x360 << 16 | 254, (256 + 1) | (128 << 9)]),
        // VOP3 v_cmp_ne_u32 with vdst 254, comparing v0 with itself: no lane is set
        ("v_cmp_ne_u32", [0xD400_0000 | 0x0c5 << 16 | 254, 256 | (256 << 9)]),
    ];
    for (what, write) in cases {
        let mut words = Vec::new();
        words.extend(a("v_mov_b32", Some(Arg::V(1)), &[Arg::Code(128)]));
        words.extend(write);
        words.extend(a("v_mov_b32", Some(Arg::V(4)), &[Arg::S(126)]));
        words.extend(a("v_lshlrev_b32", Some(Arg::V(2)), &[Arg::Code(128 + 2), Arg::V(0)]));
        words.extend(a("v_add_nc_u32", Some(Arg::V(2)), &[Arg::Lit(OUT as u32), Arg::V(2)]));
        words.extend(a("v_mov_b32", Some(Arg::V(3)), &[Arg::Code(128)]));
        // global_store_dword v[2:3], v4, off
        words.extend([0xDC70_8000, 0x007D_0402]);
        words.push(S_ENDPGM);
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            workgroup_size: [32, 1, 1],
            target: Target { wave64: super::Wave64::Native, ..Target::default() },
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&words_to_bytes(&words), &opts).unwrap();
        let mut mem = HashMap::new();
        simt::run_workgroup(&compiled.words, 32, &mut mem);
        let stored: Vec<u32> = (0..32u32).filter_map(|lane| mem.get(&(OUT + 4 * u64::from(lane))).copied()).collect();
        assert_eq!(stored, vec![u32::MAX; 32], "{what}: every lane stores exec_lo, still all ones");
    }
}

#[test]
fn a_gfx12_scalar_bit_search_takes_the_ballot_only_in_native_64_lane_subgroups() {
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| assemble(name, dst, src, Mods::default()).unwrap();
    for name in ["s_ff1_i32_b64", "s_ff0_i32_b64", "s_flbit_i32_b64"] {
        let mut words = a(name, Some(Arg::S(4)), &[Arg::S(2)]);
        words.push(S_ENDPGM);
        let code = words_to_bytes(&words);
        let ballot_finds = |wave64: super::Wave64| {
            let opts = ShaderOptions {
                stage: ShaderStage::Compute,
                wave64: true,
                workgroup_size: [64, 1, 1],
                target: Target { gfx: HostGfx::Gfx12, wave64, ..Target::default() },
                strip_custom_ext_for_validation: true,
                ..ShaderOptions::default()
            };
            let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
            assert_spirv_valid(&compiled.as_bytes());
            spirv_insts(&compiled.words)
                .iter()
                .filter(|(op, _)| matches!(*op, OP_GROUP_NON_UNIFORM_BALLOT_FIND_LSB | OP_GROUP_NON_UNIFORM_BALLOT_FIND_MSB))
                .count()
        };
        // Control: in the host's own 64-lane subgroups one ballot sees both words.
        assert_eq!(ballot_finds(super::Wave64::Native), 1, "{name}");
        // Violation: a paired 32-lane subgroup's ballot would see the low word alone.
        assert_eq!(ballot_finds(super::Wave64::Paired), 0, "{name}");
    }
}

#[test]
fn split_utof_is_gated_on_target_fact_and_matches_interpreter() {
    use crate::harness::instructions::{Reference, Runs, Start};

    const OUT: u64 = 0x2000_0000;
    let mov = |dst: u8, val: u32| {
        assemble("v_mov_b32", Some(Arg::V(dst)), &[Arg::Lit(val)], Mods::default()).unwrap()
    };
    let cvt = assemble("v_cvt_f32_u32", Some(Arg::V(1)), &[Arg::V(0)], Mods::default()).unwrap();
    let sdwa_cvt = |sel: u32, sext: bool| -> Vec<u32> {
        vec![0x7e02_0cf9, (6 << 8) | (sel << 16) | (u32::from(sext) << 19)]
    };

    // Opcode gating: default Target (RADV) emits one `OpConvertUToF`; `split_utof` splits into
    // two 16-bit `OpConvertUToF`s so upstream `OpBitFieldSExtract` cannot fold into it.
    let gate_code = words_to_bytes(&[sdwa_cvt(0, true).as_slice(), &[S_ENDPGM]].concat());
    let default_compiled = translate_gfx10_to_spirv(
        &gate_code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    let nv_compiled = translate_gfx10_to_spirv(
        &gate_code,
        &ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target {
                split_utof: true,
                ..Target::default()
            },
            strip_custom_ext_for_validation: true,
            ..ShaderOptions::default()
        },
    )
    .unwrap();
    assert_spirv_valid(&default_compiled.as_bytes());
    assert_spirv_valid(&nv_compiled.as_bytes());
    let count_utof = |words: &[u32]| {
        spirv_insts(words)
            .iter()
            .filter(|&&(op, _)| op == OP_CONVERT_U_TO_F)
            .count()
    };
    assert_eq!(count_utof(&default_compiled.words), 1);
    assert_eq!(count_utof(&nv_compiled.words), 2);

    // Bit-exactness across boundary u32 values (including ties-to-even rounding edges) and
    // across all 6 sub-dword SDWA sels with `sext` true/false.
    for val in [
        0u32,
        1,
        0x0000_ffff,
        0x0001_0000,
        0x00ff_ffff,
        0x0100_0001,
        0x0100_0003,
        0x7fff_ffff,
        0x8000_0000,
        0xffff_ff00,
        0xffff_ff80,
        0xffff_ffff,
    ] {
        let want = Reference
            .run(
                &program(std::slice::from_ref(&cvt)),
                &Start {
                    v: vec![(0, [val; 64])],
                    ..Start::default()
                },
            )
            .unwrap()
            .v[1][0];
        let insns = vec![
            mov(0, val),
            cvt.clone(),
            mov(6, OUT as u32),
            mov(7, (OUT >> 32) as u32),
            vec![0xdc70_8000, 0x007d_0106],
        ];
        let compiled = translate_gfx10_to_spirv(
            &program(&insns),
            &ShaderOptions {
                stage: ShaderStage::Compute,
                wave64: false,
                workgroup_size: [32, 1, 1],
                target: Target {
                    split_utof: true,
                    ..Target::default()
                },
                strip_custom_ext_for_validation: true,
                ..ShaderOptions::default()
            },
        )
        .unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        let mut mem = HashMap::new();
        eval_spirv_lane0(&compiled.words, &mut mem);
        assert_eq!(mem[&OUT], want, "v_cvt_f32_u32({val:#010x})");
    }

    let src0 = 0x80ff_7f01u32;
    for sel in 0..=5u32 {
        for sext in [true, false] {
            let op_words = sdwa_cvt(sel, sext);
            let want = Reference
                .run(
                    &program(std::slice::from_ref(&op_words)),
                    &Start {
                        v: vec![(0, [src0; 64])],
                        ..Start::default()
                    },
                )
                .unwrap()
                .v[1][0];
            let insns = vec![
                mov(0, src0),
                op_words,
                mov(6, OUT as u32),
                mov(7, (OUT >> 32) as u32),
                vec![0xdc70_8000, 0x007d_0106],
            ];
            let compiled = translate_gfx10_to_spirv(
                &program(&insns),
                &ShaderOptions {
                    stage: ShaderStage::Compute,
                    wave64: false,
                    workgroup_size: [32, 1, 1],
                    target: Target {
                        split_utof: true,
                        ..Target::default()
                    },
                    strip_custom_ext_for_validation: true,
                    ..ShaderOptions::default()
                },
            )
            .unwrap();
            assert_spirv_valid(&compiled.as_bytes());
            let mut mem = HashMap::new();
            eval_spirv_lane0(&compiled.words, &mut mem);
            assert_eq!(mem[&OUT], want, "sdwa cvt sel={sel} sext={sext}");
        }
    }
}

#[test]
fn empty_then_non_empty_else_if_elides_empty_arm_and_validates() {
    // Forward `s_cbranch_scc1 +1` jumps straight to the merge block (`taken == merge`),
    // producing a `Region::If` with an empty `then` arm and a non-empty `else` arm.
    // The emitter must branch directly `(cond ? merge : else_lbl)` without an empty `then` block.
    const OUT: u64 = 0x2000_0000;
    let a = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        assemble(name, dst, src, Mods::default()).unwrap()
    };
    let make = |s0_val: u32| {
        let mut words = Vec::new();
        words.extend(a("s_mov_b32", Some(Arg::S(0)), &[Arg::Lit(s0_val)]));
        words.extend(a("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit(10)]));
        words.extend(a("s_cmp_eq_u32", None, &[Arg::S(0), Arg::Code(128)]));
        let else_arm = a("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit(42)]);
        words.push(0xBF85_0000 | (else_arm.len() as u32)); // s_cbranch_scc1 +len -> skip fallthrough to merge
        words.extend(else_arm);
        words.extend(a("v_mov_b32", Some(Arg::V(6)), &[Arg::Lit(OUT as u32)]));
        words.extend(a("v_mov_b32", Some(Arg::V(7)), &[Arg::Lit((OUT >> 32) as u32)]));
        words.extend([0xDC70_8000, 0x007D_0106]); // global_store_dword v[6:7], v1, off
        words.push(S_ENDPGM);
        words_to_bytes(&words)
    };
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        vgprs: 8,
        strip_custom_ext_for_validation: true,
        ..ShaderOptions::default()
    };
    for (s0_val, want) in [(0u32, 10u32), (1u32, 42u32)] {
        let compiled = translate_gfx10_to_spirv(&make(s0_val), &opts).unwrap();
        assert_spirv_valid(&compiled.as_bytes());
        let insts = spirv_insts(&compiled.words);
        let merge_to_true = insts.windows(2).any(|w| {
            w[0].0 == OP_SELECTION_MERGE
                && w[1].0 == OP_BRANCH_CONDITIONAL
                && w[0].1[0] == w[1].1[1]
                && w[0].1[0] != w[1].1[2]
        });
        assert!(
            merge_to_true,
            "expected OpBranchConditional with true-target == selection merge"
        );
        let mut mem = HashMap::new();
        eval_spirv_lane0(&compiled.words, &mut mem);
        assert_eq!(mem[&OUT], want, "s0={s0_val}");
    }
}
