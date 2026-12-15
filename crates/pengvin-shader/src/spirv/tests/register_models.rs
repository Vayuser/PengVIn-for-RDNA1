//! NVIDIA's shapes (`nvidia_shapes`) are analyses on top of the register model, and a wrong one is
//! silent: a dominator cache that keeps a register past a write inside the region reads a stale value
//! and the module still validates. So every row validates, runs in the interpreter where it can, stores
//! something, and stores the same words with the shapes on as with them off. Each row keeps registers
//! live across the place that drops the cache and stores them at the end.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::harness::asm::{Arg, Mods, assemble};

use super::super::{
    Descriptors, DenormIndependence, HostGfx, ShaderOptions, ShaderStage, Target, Wave64,
    translate_gfx10_to_spirv,
};
use super::{S_ENDPGM, assert_spirv_valid, ray_nodes, simt, wave64, words_to_bytes};

const OUT: u64 = 0x2000_0000;

fn a(name: &str, dst: Option<Arg>, src: &[Arg]) -> Vec<u32> {
    assemble(name, dst, src, Mods::default()).unwrap_or_else(|| panic!("assemble {name}"))
}

/// `body`, then each of `shown` stored a lane at `OUT + 0x100 * index`.
fn storing(body: &[Vec<u32>], shown: &[u8]) -> Vec<u8> {
    let mut words = body.concat();
    words.extend(a(
        "v_lshlrev_b32",
        Some(Arg::V(20)),
        &[Arg::Code(130), Arg::V(0)],
    ));
    words.extend(a(
        "v_add_nc_u32",
        Some(Arg::V(20)),
        &[Arg::Lit(OUT as u32), Arg::V(20)],
    ));
    words.extend(a("v_mov_b32", Some(Arg::V(21)), &[Arg::Code(128)]));
    for (k, &reg) in shown.iter().enumerate() {
        // global_store_dword v[20:21], v<reg>, off offset:0x100 * k
        words.extend([
            0xDC70_8000 | (0x100 * k as u32),
            0x007D_0000 | u32::from(reg) << 8 | 20,
        ]);
    }
    words.push(S_ENDPGM);
    words_to_bytes(&words)
}

fn compute(paired: bool) -> ShaderOptions {
    ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: paired,
        workgroup_size: [if paired { 64 } else { 32 }, 1, 1],
        target: Target {
            wave64: if paired {
                Wave64::Paired
            } else {
                Wave64::Native
            },
            ..Target::default()
        },
        ..ShaderOptions::default()
    }
}

struct Case {
    what: String,
    code: Vec<u8>,
    opts: ShaderOptions,
    lanes: usize,
    /// Memory the program starts with.
    memory: HashMap<u64, u32>,
    /// The interpreter has no image operations: an indexed image helper is validated only.
    interpreted: bool,
}

fn case(what: &str, paired: bool, code: Vec<u8>, opts: ShaderOptions) -> Case {
    let lanes = opts.workgroup_size[0] as usize;
    let what = format!(
        "{what}, {}",
        if paired { "wave64 paired" } else { "wave32" }
    );
    Case {
        what,
        code,
        opts,
        lanes,
        memory: HashMap::new(),
        interpreted: true,
    }
}

/// Lanes leave a loop at different times: EXEC shrinks each turn, and the trip count and the saved EXEC are
/// scalar registers carried around the back edge.
fn exec_loop(paired: bool) -> Case {
    let (save, restore) = if paired {
        (
            a("s_mov_b64", Some(Arg::S(12)), &[Arg::S(126)]),
            a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(12)]),
        )
    } else {
        (
            a("s_mov_b32", Some(Arg::S(12)), &[Arg::S(126)]),
            a("s_mov_b32", Some(Arg::S(126)), &[Arg::S(12)]),
        )
    };
    let code = storing(
        &[
            a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(128)]),
            a("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(128)]),
            save,
            // loop: v4 += lane; s10 += 1; EXEC &= s10 < lane
            a("v_add_nc_u32", Some(Arg::V(4)), &[Arg::V(4), Arg::V(0)]),
            a("s_add_u32", Some(Arg::S(10)), &[Arg::S(10), Arg::Code(129)]),
            a("v_cmpx_lt_u32", None, &[Arg::S(10), Arg::V(0)]),
            vec![0xBF89_0000 | u32::from(-4i16 as u16)], // s_cbranch_execnz loop
            restore,
            a("v_mov_b32", Some(Arg::V(5)), &[Arg::S(10)]),
        ],
        &[4, 5],
    );
    case(
        "a loop that clears EXEC lane by lane",
        paired,
        code,
        compute(paired),
    )
}

/// A call drops the register cache, so the registers written before it are read back from storage after it.
fn swappc(paired: bool) -> Case {
    let swappc_s4 = 0xBE80_0000u32 | (4 << 16) | (0x21 << 8) | 4;
    let code = storing(
        &[
            a(
                "v_add_nc_u32",
                Some(Arg::V(4)),
                &[Arg::Code(128 + 7), Arg::V(0)],
            ),
            a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(128 + 5)]),
            vec![swappc_s4],
            a("v_add_nc_u32", Some(Arg::V(5)), &[Arg::S(10), Arg::V(4)]),
        ],
        &[4, 5],
    );
    case(
        "s_swappc over live registers",
        paired,
        code,
        compute(paired),
    )
}

/// The ray-node helper is called with lane registers loaded before it and stored after it.
fn ray_node_call() -> Case {
    let opts = ray_nodes::options();
    let lanes = ray_nodes::LANES;
    Case {
        what: "a lowered ray-node call, wave32".to_string(),
        code: ray_nodes::program(),
        opts,
        lanes,
        memory: ray_nodes::memory(),
        interpreted: true,
    }
}

/// Lane 1 and lane 33 write a register beyond the VGPR budget, which lives in a workgroup row.
fn spilled_row() -> Case {
    let code = storing(
        &[
            a("s_add_u32", Some(Arg::S(1)), &[Arg::S(0), Arg::Code(129)]),
            a(
                "v_writelane_b32",
                Some(Arg::V(32)),
                &[Arg::S(1), Arg::Code(129)],
            ),
            a(
                "s_add_u32",
                Some(Arg::S(1)),
                &[Arg::S(0), Arg::Code(128 + 33)],
            ),
            a(
                "v_writelane_b32",
                Some(Arg::V(32)),
                &[Arg::S(1), Arg::Code(128 + 33)],
            ),
            a(
                "v_readlane_b32",
                Some(Arg::S(2)),
                &[Arg::V(32), Arg::Code(129)],
            ),
            a("v_mov_b32", Some(Arg::V(4)), &[Arg::S(2)]),
        ],
        &[4],
    );
    let opts = ShaderOptions {
        vgprs: 32,
        target: Target {
            gfx: HostGfx::Gfx12,
            wave64: Wave64::Paired,
            ..Target::default()
        },
        ..compute(true)
    };
    case("a register spilled into the shared row", true, code, opts)
}

/// An indexed image helper keeps a pending write across its outlined call and a branch.
fn indexed_image_helper() -> Case {
    let mut words = a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(129)]);
    words.extend([0xF000_0F08, 0x0002_0804]); // image_load
    words.extend(a("s_cmp_eq_u32", None, &[Arg::S(0), Arg::Code(128)]));
    words.push(0xBF85_0001); // s_cbranch_scc1 +1
    words.extend(a(
        "s_add_u32",
        Some(Arg::S(11)),
        &[Arg::S(10), Arg::Code(129)],
    ));
    words.push(S_ENDPGM);
    let mut opts = compute(false);
    opts.target.descriptors = Descriptors::Indexed;
    let mut row = case(
        "an outlined indexed image helper",
        false,
        words_to_bytes(&words),
        opts,
    );
    row.interpreted = false;
    row
}

/// Half the lanes take one arm of an EXEC diamond that writes a lane and a scalar register, both
/// written before the diamond and stored after the merge. NVIDIA's shapes carry the register cache
/// across the diamond, so a value cached before it and kept past a write inside it is stale here.
fn masked_diamond(paired: bool) -> Case {
    let (save, restore) = if paired {
        (
            a("s_and_saveexec_b64", Some(Arg::S(12)), &[Arg::S(106)]),
            a("s_or_b64", Some(Arg::S(126)), &[Arg::S(126), Arg::S(12)]),
        )
    } else {
        (
            a("s_and_saveexec_b32", Some(Arg::S(12)), &[Arg::S(106)]),
            a("s_or_b32", Some(Arg::S(126)), &[Arg::S(126), Arg::S(12)]),
        )
    };
    let arm = [
        a("v_add_nc_u32", Some(Arg::V(4)), &[Arg::V(0), Arg::V(4)]),
        a("s_add_u32", Some(Arg::S(10)), &[Arg::S(10), Arg::Code(128 + 3)]),
    ]
    .concat();
    let skip = 0xBF88_0000 | arm.len() as u32; // s_cbranch_execz over the arm
    let code = storing(
        &[
            a("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(128 + 7)]),
            a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(128 + 5)]),
            a("v_cmp_gt_u32", None, &[Arg::Code(128 + 16), Arg::V(0)]),
            save,
            vec![skip],
            arm,
            restore,
            a("v_mov_b32", Some(Arg::V(5)), &[Arg::S(10)]),
        ],
        &[4, 5],
    );
    case(
        "a masked arm writing v and s, stored after the merge",
        paired,
        code,
        compute(paired),
    )
}

/// `results` fused sums of one register each with an addend only the run knows: they wait for one
/// decision, and are written together where it is made, under the facts that have the translation
/// flush f32 denormals itself. Each sum is just below FLT_MIN, so the decision is taken.
fn fused_group(results: u8, paired: bool) -> Case {
    let mut body = vec![
        a("v_mov_b32", Some(Arg::V(1)), &[Arg::Lit(0x0080_0000)]),
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x3f7f_ffff)]),
        a("v_mov_b32", Some(Arg::V(3)), &[Arg::Code(128)]),
    ];
    for k in 0..results {
        body.push(a(
            "v_fma_f32",
            Some(Arg::V(4 + k)),
            &[Arg::V(2), Arg::V(1), Arg::V(3)],
        ));
    }
    let shown: Vec<u8> = (4..4 + results).collect();
    let mut opts = compute(paired);
    opts.target.flushes_f32_denormals = false;
    opts.target.keeps_f32_denormals = false;
    opts.target.denorm_independence = DenormIndependence::All;
    case(
        &format!("{results} fused sums written together"),
        paired,
        storing(&body, &shown),
        opts,
    )
}

fn cases() -> Vec<Case> {
    let mut cases = vec![
        exec_loop(false),
        exec_loop(true),
        swappc(false),
        swappc(true),
        ray_node_call(),
        spilled_row(),
        indexed_image_helper(),
        masked_diamond(false),
        masked_diamond(true),
    ];
    for results in [2, 3] {
        cases.extend([fused_group(results, false), fused_group(results, true)]);
    }
    // Mesh groups of two paired waves: the all-equal diamond and a ballot loop behind an EXEC-zero branch.
    let diamond = wave64::all_equal_diamond_opts();
    cases.push(case(
        "the all-equal diamond",
        true,
        wave64::all_equal_diamond_mesh(4, OUT),
        diamond,
    ));
    for nested in [false, true] {
        let opts = ShaderOptions {
            stage: ShaderStage::Mesh,
            wave64: true,
            vgprs: 16,
            user_sgpr_count: 2,
            workgroup_size: [128, 1, 1],
            mesh_max_vertices: 128,
            mesh_max_primitives: 128,
            target: Target {
                wave64: Wave64::Paired,
                ..Target::default()
            },
            ..ShaderOptions::default()
        };
        let code = words_to_bytes(&wave64::s44b_hoisted_execz_mesh_words_with(nested));
        cases.push(case(
            &format!("ballot loops behind EXEC-zero branches, nested={nested}"),
            true,
            code,
            opts,
        ));
    }
    cases
}

/// `step`, with a panic of its own (the validator's verdict, or the interpreter's "did not terminate") naming the row.
fn named<T>(what: &str, step: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(step)).unwrap_or_else(|panic| {
        let why = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        panic!("{what}: {why}")
    })
}

#[test]
fn every_row_validates_and_stores_the_same_words_with_nvidia_shapes_on_and_off() {
    let mut shapes_reach_a_module = false;
    for case in cases() {
        let [off, on] = [false, true].map(|nvidia_shapes| {
            let what = format!("{}, nvidia_shapes={nvidia_shapes}", case.what);
            let opts = ShaderOptions {
                target: Target {
                    nvidia_shapes,
                    ..case.opts.target
                },
                ..case.opts.clone()
            };
            let compiled = translate_gfx10_to_spirv(&case.code, &opts)
                .unwrap_or_else(|e| panic!("{what}: {e}"));
            named(&what, || assert_spirv_valid(&compiled.as_bytes()));
            let mut memory = case.memory.clone();
            if case.interpreted {
                named(&what, || simt::run_workgroup(&compiled.words, case.lanes, &mut memory));
                assert_ne!(memory, case.memory, "{what}: the program stores nothing");
            }
            (compiled.words, memory)
        });
        shapes_reach_a_module |= off.0 != on.0;
        if case.interpreted {
            let mut apart: Vec<_> = (off.1.keys().chain(on.1.keys()))
                .filter(|at| off.1.get(at) != on.1.get(at))
                .map(|at| (*at, off.1.get(at).copied(), on.1.get(at).copied()))
                .collect();
            apart.sort_unstable();
            apart.dedup();
            assert!(
                apart.is_empty(),
                "{}: (address, shapes off, shapes on) differ at {:x?}",
                case.what,
                &apart[..apart.len().min(8)]
            );
        }
    }
    assert!(shapes_reach_a_module, "NVIDIA's shapes reach a module");
}

/// S8:  ops with exec as dst store the computed value direct. Ballot
/// reconstruction intersected the result with the active lane set, so a merge
/// ( exec, exec, saved) under a partial exec collapsed the restored
/// mask to the active bits. Sequence: save full exec, shrink exec_lo to lane 0
/// via an exec-dst , full-mask restore via paired , shrink
/// again, merge back via exec-dst , snapshot s126 into v5, and run an
/// execz-guarded arm on v4. Lane 0s snapshot must read the full lo mask (s126
/// preserved) and its arm result must be stored (active lane non-zero).
#[test]
fn exec_dst_b32_direct_store_preserves_sgpr126() {
    let mut opts = compute(true);
    opts.workgroup_size = [64, 1, 1];
    let code = storing(
        &[
            a("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(128 + 7)]),
            a("s_mov_b64", Some(Arg::S(12)), &[Arg::S(126)]),
            a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(128 + 1)]),
            a("s_and_b32", Some(Arg::S(126)), &[Arg::S(126), Arg::S(10)]),
            a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(12)]),
            a("s_mov_b32", Some(Arg::S(11)), &[Arg::Lit(0xFFFF_FFFF)]),
            a("s_and_b32", Some(Arg::S(126)), &[Arg::S(126), Arg::S(11)]),
            a("s_and_b32", Some(Arg::S(126)), &[Arg::S(126), Arg::S(10)]),
            a("s_or_b32", Some(Arg::S(126)), &[Arg::S(126), Arg::S(12)]),
            a("v_mov_b32", Some(Arg::V(5)), &[Arg::S(126)]),
            vec![0xBF88_0001], // s_cbranch_execz over the arm
            a("v_add_nc_u32", Some(Arg::V(4)), &[Arg::V(0), Arg::V(4)]),
        ],
        &[4, 5],
    );
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let mut memory: HashMap<u64, u32> = HashMap::new();
    simt::run_workgroup(&compiled.words, 64, &mut memory);
    let at = |lane: u64, slot: u64| memory.get(&(OUT + lane * 4 + slot * 0x100)).copied().unwrap_or(0);
    assert_eq!(at(0, 1), 0xFFFF_FFFF, "sgpr126 exec_lo preserved by direct exec-dst store");
    assert_eq!(at(0, 0), 7, "lane 0 arm result stored under merged exec");
}
