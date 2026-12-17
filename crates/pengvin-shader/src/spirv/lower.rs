
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::gfx10::{Encoding, Fields, Instruction, NULL, Operand};
use crate::native::export_slots;

pub(crate) fn inline_const(code: u8) -> Option<u32> {
    let float = |f: f32| Some(f.to_bits());
    match code {
        128..=192 => Some(u32::from(code) - 128),
        193..=208 => Some((192 - i32::from(code)) as u32),
        240 => float(0.5),
        241 => float(-0.5),
        242 => float(1.0),
        243 => float(-1.0),
        244 => float(2.0),
        245 => float(-2.0),
        246 => float(4.0),
        247 => float(-4.0),
        248 => Some(0x3E22_F983),
        _ => None,
    }
}

use super::builder::{SpirvBuilder, StructKind};
use super::cfg::{BasicBlock, Cfg, CfgPlan, Region, SmRegion, SmTail};
use super::exact::Counts;
use super::ops::*;
use super::pcrel::CodeReads;
use super::{CompiledShader, MeshTopology, ShaderOptions, ShaderStage, SpirvError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum RegKey {
    S(u8),
    V(u8),
    Scc,
    ExecLane,
}

#[derive(Clone, Copy)]
pub(crate) struct CachedSBufferVSharp {
    pub base_lo: u32,
    pub hi16: u32,
    pub unstrided: u32,
    pub scaled_lo: u32,
    pub scaled_hi: u32,
    pub limit_lo: u32,
}

#[derive(Clone, Copy)]
pub(crate) enum TableCbvSlot {
    Native { desc_var: u32 },
    Software { base_var: u32, limit_var: u32 },
}

/// The registers a region wrote, so the dominator cache drops what the region changed.
#[derive(Default, Clone, Copy)]
pub(crate) struct WrittenRegs {
    sgpr: [u64; 2],
    vgpr: [u64; 4],
    scc: bool,
}

impl WrittenRegs {
    #[inline]
    pub(crate) fn set_sgpr(&mut self, code: u8) {
        let idx = usize::from(code & 0x7F);
        self.sgpr[idx >> 6] |= 1u64 << (idx & 63);
    }

    #[inline]
    pub(crate) fn has_sgpr(&self, code: u8) -> bool {
        let idx = usize::from(code & 0x7F);
        (self.sgpr[idx >> 6] >> (idx & 63)) & 1 != 0
    }

    #[inline]
    pub(crate) fn set_vgpr(&mut self, reg: u8) {
        let idx = usize::from(reg);
        self.vgpr[idx >> 6] |= 1u64 << (idx & 63);
    }

    #[inline]
    pub(crate) fn has_vgpr(&self, reg: u8) -> bool {
        let idx = usize::from(reg);
        (self.vgpr[idx >> 6] >> (idx & 63)) & 1 != 0
    }

    #[inline]
    pub(crate) fn set_all_vgprs(&mut self) {
        self.vgpr = [u64::MAX; 4];
    }

    #[inline]
    pub(crate) fn set_scc(&mut self) {
        self.scc = true;
    }

    #[inline]
    pub(crate) fn union_with(&mut self, other: &WrittenRegs) {
        self.sgpr[0] |= other.sgpr[0];
        self.sgpr[1] |= other.sgpr[1];
        self.vgpr[0] |= other.vgpr[0];
        self.vgpr[1] |= other.vgpr[1];
        self.vgpr[2] |= other.vgpr[2];
        self.vgpr[3] |= other.vgpr[3];
        self.scc |= other.scc;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaneBoolMode {
    FullBallot,
    LocalOnly,
    RegionPhiOnly,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SgprMaskUse {
    Dead,
    LaneBitOnly,
    LiveScalar,
}

fn lane_mask_dst_sgpr(inst: &Instruction, wave64: bool) -> Option<u8> {
    let name = inst.name()?;
    let fields = inst.fields(wave64);
    let Fields::Valu(v) = fields else {
        return None;
    };
    let code = if name.starts_with("v_cmp_") {
        match v.dst {
            Some(Operand::Scalar { code, .. }) => code,
            _ => 106,
        }
    } else if matches!(
        name,
        "v_add_co_u32"
            | "v_sub_co_u32"
            | "v_subrev_co_u32"
            | "v_add_co_ci_u32"
            | "v_sub_co_ci_u32"
            | "v_subrev_co_ci_u32"
    ) {
        match v.carry {
            Some(Operand::Scalar { code, .. }) => code,
            _ => 106,
        }
    } else if matches!(
        name,
        "v_div_scale_f32" | "v_div_scale_f64" | "v_mad_u64_u32" | "v_mad_i64_i32"
    ) {
        match v.carry {
            Some(Operand::Scalar { code, .. }) => code,
            _ => return None,
        }
    } else {
        return None;
    };
    if code == NULL || code >= 108 || (wave64 && code >= 107) {
        return None;
    }
    Some(code)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SaluBoolKind {
    Mov,
    Not,
    And,
    Or,
    Xor,
    AndN2,
    OrN2,
    Nand,
    Nor,
    Xnor,
}

impl SaluBoolKind {
    pub(crate) fn writes_scc(self) -> bool {
        !matches!(self, Self::Mov)
    }

    pub(crate) fn is_unary(self) -> bool {
        matches!(self, Self::Mov | Self::Not)
    }
}

pub(crate) fn classify_salu_bool(name: &str, wave64: bool) -> Option<SaluBoolKind> {
    let base = if wave64 {
        name.strip_suffix("_b64")?
    } else {
        name.strip_suffix("_b32")?
    };
    match base {
        "s_mov" => Some(SaluBoolKind::Mov),
        "s_not" => Some(SaluBoolKind::Not),
        "s_and" => Some(SaluBoolKind::And),
        "s_or" => Some(SaluBoolKind::Or),
        "s_xor" => Some(SaluBoolKind::Xor),
        "s_andn2" => Some(SaluBoolKind::AndN2),
        "s_orn2" => Some(SaluBoolKind::OrN2),
        "s_nand" => Some(SaluBoolKind::Nand),
        "s_nor" => Some(SaluBoolKind::Nor),
        "s_xnor" => Some(SaluBoolKind::Xnor),
        _ => None,
    }
}

fn operand_has_lane_bool(
    op: &Operand,
    avail: &[bool; 128],
    wave64: bool,
    can_use_exec_bit: bool,
) -> Option<bool> {
    // Returns `Some(uses_cache)` where `uses_cache` is true if this operand is a cached SGPR or EXEC.
    match *op {
        Operand::Scalar { code, .. } if code == 126 && can_use_exec_bit => Some(true),
        Operand::Scalar { code, .. } if code < 108 && (!wave64 || code < 107) => {
            avail[usize::from(code)].then_some(true)
        }
        Operand::Const(128) | Operand::Const(193) | Operand::Literal(0) => Some(false),
        Operand::Literal(u32::MAX) if !wave64 => Some(false),
        _ => None,
    }
}

fn salu_bool_dst_and_srcs(
    inst: &Instruction,
    wave64: bool,
) -> Option<(SaluBoolKind, u8, Operand, Option<Operand>)> {
    let name = inst.name()?;
    let kind = classify_salu_bool(name, wave64)?;
    let Fields::Sop { dst, src, .. } = inst.fields(wave64) else {
        return None;
    };
    let Some(Operand::Scalar { code, .. }) = dst else {
        return None;
    };
    if code == NULL || code >= 108 || (wave64 && code >= 107) {
        return None;
    }
    let s0 = src.first().copied()?;
    let s1 = if kind.is_unary() {
        None
    } else {
        Some(src.get(1).copied()?)
    };
    Some((kind, code, s0, s1))
}

struct MeshGrid {
    group: u32,
    start: u32,
    join: u32,
}

pub(crate) struct LoweringCtx<'a> {
    pub b: SpirvBuilder,
    pub cfg: &'a Cfg,
    pub opts: &'a ShaderOptions,
    pub wave64: bool,

    sgpr_vars: [Option<u32>; 128],
    vertex_origins: [Option<u32>; 128],
    tracks_vertex_origin: [bool; 128],
    vgpr_vars: [Option<u32>; 256],
    pub(super) vgpr_array_var: Option<u32>,
    vgpr_array_len: u32,
    scc_var: u32,

    pub(super) cache: HashMap<RegKey, u32>,
    pub(super) mbcnt_low: Option<(u32, u32, u32)>,
    /// The translation flushes f32 denormals itself: the host cannot take `DenormFlushToZero` for
    /// f32 alone.
    pub(super) flush_f32: bool,
    pub(super) fp_clean: super::fp_clean::FpClean,
    pub(super) flushed_f32: HashMap<(u32, u32), u32>,
    pub(super) flush_alias: HashMap<u32, u32>,
    /// Fused results written unsettled, each owed its FLT_MIN decision when the group closes.
    pub(super) fused_group: Vec<super::valu::PendingFused>,
    pub(super) fused_any: Option<u32>,
    pub(super) fused_grouping: bool,
    nvidia_shapes: bool,
    written_track: Vec<WrittenRegs>,
    pub(crate) sbuffer_vsharp_cache: HashMap<[u32; 3], CachedSBufferVSharp>,
    pub(super) pack_tsharp_late: bool,
    pub(super) loop_format: Option<([usize; 2], u8, super::mem::TypedVSharp)>,
    pub(super) loop_images: Option<[(usize, [u32; 2]); 2]>,
    pub(super) tsharp_cache: HashMap<[u32; 3], [u32; 2]>,

    subgroup_local_id_var: Option<u32>,
    workgroup_id_var: Option<u32>,
    mesh_grid: Option<MeshGrid>,
    local_invocation_id_var: Option<u32>,
    local_invocation_index_var: Option<u32>,
    lds_var: Option<u32>,
    pub lds_dwords: u32,
    lds_sink: bool,
    scratch_var: Option<u32>,
    scratch_dwords: u32,

    pub(crate) ps_plan: super::psin::PsPlan,
    ps_color_outputs: BTreeMap<(u8, u8), u32>,
    ps_depth_out: Option<u32>,
    ps_stencil_out: Option<u32>,
    ps_sample_mask_out: Option<u32>,
    vs_pos_out: Option<u32>,
    vs_clip_out: Option<u32>,
    vs_cull_out: Option<u32>,
    vs_param_outputs: BTreeMap<u8, u32>,
    mesh_pos_out: Option<u32>,
    mesh_prim_indices_out: Option<u32>,
    mesh_cull_prim_out: Option<u32>,
    mesh_param_outputs: BTreeMap<u8, u32>,
    mesh_outputs_set: bool,
    mesh_fallback: Option<super::mesh_fallback::MeshFallbackLayout>,
    subgroup_id_var: Option<u32>,
    shared_vgpr_var: Option<u32>,
    frag_coord_var: Option<u32>,
    pub(crate) barriers_left_out: HashSet<usize>,
    pub(crate) resource_barrier_memory: u32,
    pub(crate) ray_nodes_fn: Option<u32>,
    pub(crate) formatted_load_x_fn: [Option<u32>; 2],
    pub(crate) turns_fn: Option<u32>,
    num_workgroups_var: Option<u32>,

    pub uses_raw_desc: bool,
    pub(super) d3_mf_hi_idx: u32,
    pub uses_bvh64: bool,
    pub uses_demote: bool,

    pub(crate) pc_var: Option<u32>,
    pub(crate) loops: Vec<(u32, u32, bool)>,
    pub(crate) exit_var: Option<u32>,
    pub(crate) lane_gate: Option<u32>,
    pub(crate) lane_regs: HashMap<u8, super::execflow::LaneReg>,
    lane_slots: HashMap<(u8, u8), u32>,
    pub(crate) reductions: HashMap<usize, super::reduce::Reduction>,
    pub(crate) lane_live: Option<(u32, u32)>,
    pub(super) selected_addend: Option<(usize, u32)>,
    scalar_cache_only: bool,
    pub(super) coherent: bool,
    pub(super) software_only: bool,
    pub(crate) at: u32,
    pub(crate) valu_name: &'static str,
    pub(crate) exec_in: Vec<super::execflow::ExecState>,
    vgpr_live_in: Vec<super::execflow::VgprSet>,
    vgpr_live_out: Vec<[bool; 256]>,
    vgpr_obs_out: Vec<[u64; 4]>,
    sgpr_live_out: Vec<[bool; 128]>,
    scc_live_out: Vec<bool>,
    unmasked_vgprs: Option<[u64; 4]>,
    pub(crate) exec_all: bool,
    pub(crate) exec_nonempty: bool,
    pub(crate) in_region: bool,
    region_ballots: HashMap<u32, (u32, u8, bool)>,
    pub(crate) region_pending: BTreeMap<u8, (u32, u8, bool, bool)>,
    region_local_killed: Vec<u8>,
    pub(crate) lane_bool_cache: HashMap<u8, u32>,
    pub(crate) lane_bool_pass_active: bool,
    pub(crate) cur_lane_bool_mode: LaneBoolMode,
    pub(crate) cur_elide_salu_bool: bool,
    pub(crate) cur_cache_salu_bool: bool,
    pub(crate) active_subgroup_mask: Option<(u32, u32)>,
    pub(super) ray_lane_predicates: bool,
    region_coop_vars: Vec<(u32, u32)>,
    region_coop_pred_vars: Vec<u32>,
    region_unmapped: Option<u8>,
    pub(crate) literal_samplers: std::collections::HashSet<usize>,
    pub(crate) indexed_literal_sampler_map: HashMap<usize, [u32; 4]>,
    pub(crate) indexed_literal_samplers: Vec<([u32; 4], bool, u32)>,
    pub(crate) indexed_samp_lod: Option<[u32; 2]>,
    pub(crate) indexed_view_min_lod: Option<u32>,
    pub(crate) indexed_img_load_fns: HashMap<(u8, bool, bool, bool), u32>,
    pub(crate) indexed_img_store_fns: HashMap<(u32, bool, bool), u32>,
    pub(crate) indexed_img_resinfo_fns: HashMap<(u8, bool), u32>,
    pub(crate) fused_tiny_fn: Option<u32>,
    pub(crate) fma_odd_fn: Option<u32>,
    pub(crate) log2_fn: Option<u32>,
    pub(crate) quads: bool,

    pub fmt_table_var: Option<u32>,
    pub norm_inv_var: Option<u32>,
    pub card_fmt_var: [Option<u32>; 2],
    pub typed_fmt_var: Option<u32>,
    pub(super) guarded_formats: Vec<super::mem::GuardedFormat>,
    half_rounds: HashMap<usize, super::rounding::Rounds>,
    pub(crate) half_by_variable: bool,
    round_half_var: Option<u32>,
    pub(crate) harness: Option<super::harness::State>,

    code: &'a CodeReads,
    code_var: Option<u32>,
    pub(super) code_space: bool,
    pub(crate) plan: &'a super::task::Plan,
    pub(super) space: super::task::Space,
    task: super::task::Vars,
    pub(crate) table_cbv: super::table_cbv::TableCbvPlan,
    pub(crate) table_cbv_slots: Vec<TableCbvSlot>,
    pub(crate) buffer_modes: HashMap<usize, super::buffer_modes::KnownModes>,

    pub(crate) w64_pair_sync_fn: Option<u32>,
    pub(crate) w64: super::wave64::Wave64Vars,
    pub(crate) pending_rfl: Vec<(u8, u32)>,
    pub(crate) coop_inline_depth: u32,
    pub(crate) w64_local_half: bool,

    pub(crate) rq: &'a super::rayquery::Plan,
    pub(crate) rq_vars: Vec<Option<u32>>,
    pub(crate) rq_inited_vars: Vec<Option<u32>>,
    pub(crate) rq_merge_sel_vars: Vec<Option<u32>>,
    pub(crate) rq_cur_block: Option<usize>,
    pub(crate) rq_cb_orig_block: Option<usize>,
    pub(crate) rq_cb_commit_capture: Option<(u8, usize, bool, u32)>,
    pub(crate) rq_cb_cand_tri_var: Option<u32>,
    pub(crate) w64_local_scc64: HashSet<usize>,
    pub(crate) w64_guarded_waterfalls: HashSet<usize>,
    pub(crate) w64_local_vcc_branches: HashSet<usize>,
    pub(crate) w64_deferred_rfl: Option<super::wave64::DeferredRflCtx>,
    pub(crate) w64_hoist: Option<super::wave64::HoistCtx>,
    pub(crate) w64_hoist_flags: Vec<u32>,
    pub(crate) w64_lds_in: Vec<(bool, bool)>,
    pub(crate) w64_lds_written: bool,
    pub(crate) w64_lds_read: bool,
    pub(crate) last_block: Option<usize>,
}

/// A no-LDS group can span two CUs on RADV and a barrier wait leaves stale CU L0/K$ lines (GFX12 defaults to CU scope):
/// classes that may carry data between waves take device cache scope (`RAW_DESC_FLAG_COHERENT` / `Volatile`).
/// Using LDS no longer drops that semantics: skin/SSS-style compute touches global/UAV memory
/// around `s_barrier` while also using LDS, and a workgroup-memory-only barrier there raced
/// the stores of other waves (`PENGVIN_WAVE_FMINMAX=0` restores the legacy LDS drop).
fn resource_barrier_memory(cfg: &Cfg, opts: &ShaderOptions, workgroup: [u32; 3]) -> u32 {
    resource_barrier_memory_gated(cfg, opts, workgroup, super::reduce::wave_fminmax_enabled())
}

fn resource_barrier_memory_gated(
    cfg: &Cfg,
    opts: &ShaderOptions,
    workgroup: [u32; 3],
    wave_fminmax: bool,
) -> u32 {
    let wave = if opts.wave64 { 64 } else { 32 };
    if opts.stage != ShaderStage::Compute
        || (cfg.uses_lds && !wave_fminmax)
        || workgroup.iter().product::<u32>() <= wave
    {
        return 0;
    }
    let (mut reads, mut writes, mut barrier) = (0, 0, false);
    for inst in cfg.blocks.iter().flat_map(|block| &block.insts) {
        let Some(name) = inst.name() else { continue };
        barrier |= name == "s_barrier";
        let access = match inst.encoding {
            Encoding::Mubuf => name.strip_prefix("buffer_"),
            Encoding::Mtbuf => name.strip_prefix("tbuffer_"),
            Encoding::Smem => name.strip_prefix("s_buffer_"),
            Encoding::Global => name.strip_prefix("global_"),
            Encoding::Flat => name.strip_prefix("flat_"),
            Encoding::Mimg => name.strip_prefix("image_"),
            _ => None,
        };
        if let Some(access) = access {
            let memory = if inst.encoding == Encoding::Mimg { MEM_SEM_IMAGE_MEMORY } else { MEM_SEM_UNIFORM_MEMORY };
            let atomic = access.starts_with("atomic_");
            if atomic || access == "load" || access.starts_with("load_") { reads |= memory; }
            if atomic || access == "store" || access.starts_with("store_") { writes |= memory; }
        }
    }
    if barrier { reads & writes } else { 0 }
}

pub(crate) fn lower_program<'a>(
    cfg: &'a Cfg,
    opts: &'a ShaderOptions,
    plan: &'a super::task::Plan,
    rq: &'a super::rayquery::Plan,
) -> Result<CompiledShader, SpirvError> {
    let code = &plan.code;
    let vgpr_count = cfg.max_vgpr.max(opts.vgprs).clamp(1, 256);
    let harness = match opts.harness {
        Some(mode) => Some(super::harness::State::new(&plan.program, opts.wave64, vgpr_count, mode)?),
        None => None,
    };
    let exec_model = match opts.stage {
        _ if harness.is_some() => EXEC_MODEL_GL_COMPUTE,
        ShaderStage::Compute => EXEC_MODEL_GL_COMPUTE,
        ShaderStage::Vertex => EXEC_MODEL_VERTEX,
        ShaderStage::Pixel => EXEC_MODEL_FRAGMENT,
        ShaderStage::Mesh if opts.target.emulate_mesh => EXEC_MODEL_GL_COMPUTE,
        ShaderStage::Mesh => EXEC_MODEL_MESH_EXT,
        ShaderStage::Amplification => EXEC_MODEL_TASK_EXT,
        ShaderStage::Geometry => EXEC_MODEL_GEOMETRY,
        ShaderStage::Hull => EXEC_MODEL_TESS_CONTROL,
        ShaderStage::Domain => EXEC_MODEL_TESS_EVAL,
    };

    let mut b = SpirvBuilder::new(exec_model, &opts.entry_point);
    if opts.target.wave64 == super::Wave64::Paired {
        b.enable_vulkan_memory_model();
    }
    b.add_capability(CAP_SIGNED_ZERO_INF_NAN_PRESERVE);
    for width in [16, 32, 64] {
        b.add_execution_mode(EXEC_MODE_SIGNED_ZERO_INF_NAN_PRESERVE, &[width]);
    }
    // The console runs f32 with denormals flushed and keeps those of halves and doubles. A host
    // that cannot take the mode for f32 alone gets the flush in the translation (`flush_f32`).
    if opts.target.declares_f32_flush() {
        b.add_capability(CAP_DENORM_FLUSH_TO_ZERO);
        b.add_execution_mode(EXEC_MODE_DENORM_FLUSH_TO_ZERO, &[32]);
    }
    let (by_host, half_rounds) =
        super::rounding::execution(cfg, opts.float_mode, opts.target.rounds_halves_toward_zero);
    if by_host {
        b.add_capability(CAP_ROUNDING_MODE_RTZ);
        for width in [16, 64] {
            b.add_execution_mode(EXEC_MODE_ROUNDING_MODE_RTZ, &[width]);
        }
    }

    let wg = if harness.is_some() {
        [if opts.wave64 { 64 } else { 32 }, 1, 1]
    } else if let Some(lanes) = super::flat_local_size(opts) {
        [lanes, 1, 1]
    } else {
        [
            opts.workgroup_size[0].max(1),
            opts.workgroup_size[1].max(1),
            opts.workgroup_size[2].max(1),
        ]
    };
    let quad_derivatives = super::quad_derivatives(cfg, opts, wg);
    match opts.stage {
        _ if harness.is_some() => {
            b.add_execution_mode(EXEC_MODE_LOCAL_SIZE, &wg);
        }
        ShaderStage::Compute => {
            b.add_execution_mode(EXEC_MODE_LOCAL_SIZE, &wg);
            if let Some((capability, mode)) = quad_derivatives {
                b.add_capability(capability);
                b.add_extension("SPV_KHR_compute_shader_derivatives");
                b.add_execution_mode(mode, &[]);
            }
        }
        ShaderStage::Pixel => {
            b.add_execution_mode(EXEC_MODE_ORIGIN_UPPER_LEFT, &[]);
            if opts.db_shader_control & DEPTH_BEFORE_SHADER != 0 {
                b.add_execution_mode(EXEC_MODE_EARLY_FRAGMENT_TESTS, &[]);
            }
        }
        ShaderStage::Mesh if opts.target.emulate_mesh => {
            b.add_execution_mode(EXEC_MODE_LOCAL_SIZE, &wg);
        }
        ShaderStage::Mesh => {
            b.add_capability(CAP_MESH_SHADING_EXT);
            b.add_extension("SPV_EXT_mesh_shader");
            b.add_execution_mode(EXEC_MODE_LOCAL_SIZE, &wg);
            let max_v = opts.mesh_max_vertices.clamp(1, 256);
            let max_p = opts.mesh_max_primitives.clamp(1, 256);
            b.add_execution_mode(EXEC_MODE_OUTPUT_VERTICES, &[max_v]);
            b.add_execution_mode(EXEC_MODE_OUTPUT_PRIMITIVES_EXT, &[max_p]);
            let topo = match opts.mesh_topology {
                MeshTopology::Points => EXEC_MODE_OUTPUT_POINTS,
                MeshTopology::Lines => EXEC_MODE_OUTPUT_LINES_EXT,
                MeshTopology::Triangles => EXEC_MODE_OUTPUT_TRIANGLES_EXT,
            };
            b.add_execution_mode(topo, &[]);
        }
        ShaderStage::Amplification => {
            b.add_capability(CAP_MESH_SHADING_EXT);
            b.add_extension("SPV_EXT_mesh_shader");
            b.add_execution_mode(EXEC_MODE_LOCAL_SIZE, &wg);
        }
        ShaderStage::Geometry => {
            b.add_capability(CAP_GEOMETRY);
            b.add_execution_mode(EXEC_MODE_INPUT_POINTS, &[]);
            b.add_execution_mode(EXEC_MODE_OUTPUT_TRIANGLE_STRIP, &[]);
            b.add_execution_mode(EXEC_MODE_OUTPUT_VERTICES, &[3]);
            b.add_execution_mode(EXEC_MODE_INVOCATIONS, &[1]);
        }
        ShaderStage::Hull => {
            b.add_capability(CAP_TESSELLATION);
            b.add_execution_mode(EXEC_MODE_OUTPUT_VERTICES, &[3]);
        }
        ShaderStage::Domain => {
            b.add_capability(CAP_TESSELLATION);
            b.add_execution_mode(EXEC_MODE_TRIANGLES, &[]);
            b.add_execution_mode(EXEC_MODE_SPACING_EQUAL, &[]);
            b.add_execution_mode(EXEC_MODE_VERTEX_ORDER_CW, &[]);
        }
        ShaderStage::Vertex => {}
    }

    let plain_build = harness.is_none() && opts.probe.is_none();
    let nvidia_shapes = opts.target.nvidia_shapes && plain_build;
    let scc_var = {
        let bool_ty = b.ty_bool();
        let const_false = b.const_bool(false);
        b.local_var_init(bool_ty, const_false)
    };

    let mut lane_regs: HashMap<u8, super::execflow::LaneReg> =
        if opts.target.wave64 == super::Wave64::Paired || !super::every_lane_on_host(opts) {
            super::execflow::lane_regs(cfg, opts.wave64)
                .into_iter()
                .filter(|&(reg, _)| !(opts.wave64 && opts.vgprs != 0 && u16::from(reg) >= opts.vgprs))
                .collect()
        } else {
            HashMap::new()
        };
    if rq.is_active() {
        for r in rq.written_vgprs(opts.wave64) {
            lane_regs.remove(&r);
        }
    }
    let w64_plan =
        super::wave64::Wave64Plan::analyze(cfg, opts, wg, harness.is_some(), &lane_regs, rq);
    let w64_uniform_rfl = if w64_plan.active && harness.is_none() {
        super::wave64::compute_uniform_readfirstlanes(cfg, opts, rq)
    } else {
        HashSet::new()
    };
    let w64_local_ballots = if w64_plan.active && harness.is_none() {
        super::wave64::compute_local_ballots(cfg, &lane_regs)
    } else {
        HashSet::new()
    };

    let lds_limits = opts.target.lds_limits;
    let max_lds_bytes: u32 = match opts.stage {
        ShaderStage::Mesh => lds_limits.mesh,
        ShaderStage::Amplification => lds_limits
            .task
            .saturating_sub(4 * (opts.payload_bytes.div_ceil(4) + 1) + super::task::LAUNCH_BYTES)
            .max(4),
        _ => lds_limits.compute,
    }
    .saturating_sub(w64_plan.reserved_lds_bytes)
    .max(4);
    let lds_dwords = if cfg.uses_lds {
        let bytes = if opts.lds_bytes > 0 {
            opts.lds_bytes.min(max_lds_bytes)
        } else {
            max_lds_bytes
        };
        bytes.div_ceil(4).clamp(1, max_lds_bytes / 4)
    } else {
        0
    };

    let scratch_dwords = if cfg.uses_scratch {
        let bytes = if opts.scratch_bytes > 0 {
            opts.scratch_bytes
        } else {
            4096
        };
        bytes.div_ceil(4).clamp(1, 16384)
    } else {
        0
    };

    let mut tracks_vertex_origin = [false; 128];
    if opts.vertex_buffer_extents.0 && opts.stage == ShaderStage::Vertex && harness.is_none() {
        for inst in cfg.blocks.iter().flat_map(|b| &b.insts) {
            if inst.name().is_some_and(super::mem::vertex_buffer_load)
                && let Fields::Buffer { rsrc: Operand::Scalar { code, .. }, idxen: true, lds: false, .. } = inst.fields(opts.wave64)
            {
                for k in 0..4 {
                    tracks_vertex_origin[usize::from(code.saturating_add(k) & 0x7f)] = true;
                }
            }
        }
    }

    let first_user_sgpr: u8 = if opts.stage == ShaderStage::Mesh && opts.ngg_es_verts != 0 { 8 } else { 0 };
    let table_cbv = super::table_cbv::analyze(cfg, opts, first_user_sgpr);
    let table_cbv_slots = Vec::with_capacity(table_cbv.slot_count);

    let mut ctx = LoweringCtx {
        b,
        cfg,
        opts,
        wave64: opts.wave64,
        sgpr_vars: [None; 128],
        vertex_origins: [None; 128],
        tracks_vertex_origin,
        vgpr_vars: [None; 256],
        vgpr_array_var: None,
        vgpr_array_len: u32::from(vgpr_count),
        scc_var,
        cache: HashMap::new(),
        mbcnt_low: None,
        flush_f32: !opts.target.declares_f32_flush(),
        fp_clean: super::fp_clean::FpClean::default(),
        flushed_f32: HashMap::new(),
        flush_alias: HashMap::new(),
        fused_group: Vec::new(),
        fused_any: None,
        fused_grouping: false,
        nvidia_shapes,
        written_track: Vec::new(),
        sbuffer_vsharp_cache: HashMap::new(),
        tsharp_cache: HashMap::new(),
        loop_format: None,
        loop_images: None,
        pack_tsharp_late: opts.stage == ShaderStage::Compute
            && opts.target.gfx == super::HostGfx::Gfx12
            && opts.target.native_lanes()
            && !opts.wave64
            && quad_derivatives.is_none()
            && plain_build
            && !rq.is_active()
            && cfg
                .blocks
                .iter()
                .flat_map(|block| &block.insts)
                .filter(|inst| inst.encoding == Encoding::Mimg)
                .nth(1)
                .is_some(),
        subgroup_local_id_var: None,
        workgroup_id_var: None,
        mesh_grid: None,
        local_invocation_id_var: None,
        local_invocation_index_var: None,
        lds_var: None,
        lds_dwords,
        lds_sink: lds_dwords.max(1) < max_lds_bytes / 4,
        scratch_var: None,
        scratch_dwords,
        ps_plan: super::psin::PsPlan::default(),
        ps_color_outputs: BTreeMap::new(),
        ps_depth_out: None,
        ps_stencil_out: None,
        ps_sample_mask_out: None,
        vs_pos_out: None,
        vs_clip_out: None,
        vs_cull_out: None,
        vs_param_outputs: BTreeMap::new(),
        mesh_pos_out: None,
        mesh_prim_indices_out: None,
        mesh_cull_prim_out: None,
        mesh_param_outputs: BTreeMap::new(),
        mesh_outputs_set: false,
        mesh_fallback: None,
        subgroup_id_var: None,
        shared_vgpr_var: None,
        frag_coord_var: None,
        barriers_left_out: if opts.stage == ShaderStage::Mesh { cfg.barriers_left_out() } else { HashSet::new() },
        resource_barrier_memory: resource_barrier_memory(cfg, opts, wg),
        ray_nodes_fn: None,
        formatted_load_x_fn: [None; 2],
        turns_fn: None,
        num_workgroups_var: None,
        uses_raw_desc: false,
        d3_mf_hi_idx: 0,
        uses_bvh64: false,
        uses_demote: false,
        pc_var: None,
        loops: Vec::new(),
        exit_var: None,
        lane_gate: None,
        lane_regs,
        lane_slots: HashMap::new(),
        reductions: HashMap::new(),
        lane_live: None,
        selected_addend: None,
        scalar_cache_only: !cfg.blocks.iter().any(|b| {
            b.insts.iter().any(|i| {
                i.name()
                    .is_some_and(|n| n.starts_with("s_dcache_inv") || n == "s_gl1_inv")
            })
        }),
        coherent: false,
        software_only: false,
        at: 0,
        valu_name: "",
        exec_in: Vec::new(),
        vgpr_live_in: Vec::new(),
        vgpr_live_out: Vec::new(),
        vgpr_obs_out: Vec::new(),
        sgpr_live_out: Vec::new(),
        scc_live_out: Vec::new(),
        unmasked_vgprs: None,
        in_region: false,
        region_ballots: HashMap::new(),
        region_pending: BTreeMap::new(),
        region_local_killed: Vec::new(),
        lane_bool_cache: HashMap::new(),
        lane_bool_pass_active: false,
        cur_lane_bool_mode: LaneBoolMode::FullBallot,
        cur_elide_salu_bool: false,
        cur_cache_salu_bool: false,
        active_subgroup_mask: None,
        ray_lane_predicates: opts.stage == ShaderStage::Compute
            && opts.target.gfx == super::HostGfx::Gfx12
            && opts.target.native_lanes()
            && opts.target.ray_nodes == super::RayNodes::Native
            && !opts.wave64
            && plain_build
            && !rq.is_active()
            && quad_derivatives.is_none()
            && opts.card_check.is_none()
            && opts.card_range.is_none()
            && !cfg.uses_dynamic_vgprs
            && cfg.uses_lds
            && wg.iter().copied().try_fold(1u32, u32::checked_mul) == Some(32)
            && cfg
                .blocks
                .iter()
                .flat_map(|block| &block.insts)
                .any(|inst| inst.name() == Some("image_bvh64_intersect_ray")),
        region_coop_vars: Vec::new(),
        region_coop_pred_vars: Vec::new(),
        region_unmapped: None,
        literal_samplers: if opts.target.descriptors == super::Descriptors::Indexed
            || opts.target.gfx == super::HostGfx::Gfx10_3
        {
            std::collections::HashSet::new()
        } else {
            super::execflow::literal_samplers(cfg, opts.wave64)
        },
        indexed_literal_sampler_map: if opts.target.descriptors == super::Descriptors::Indexed {
            super::execflow::eval_literal_samplers(cfg, opts.wave64)
        } else {
            HashMap::new()
        },
        indexed_literal_samplers: Vec::new(),
        indexed_samp_lod: None,
        indexed_view_min_lod: None,
        indexed_img_load_fns: HashMap::new(),
        indexed_img_store_fns: HashMap::new(),
        indexed_img_resinfo_fns: HashMap::new(),
        fused_tiny_fn: None,
        fma_odd_fn: None,
        log2_fn: None,
        quads: opts.stage == ShaderStage::Pixel || quad_derivatives.is_some(),
        exec_all: false,
        exec_nonempty: false,
        fmt_table_var: None,
        norm_inv_var: None,
        card_fmt_var: [None; 2],
        typed_fmt_var: None,
        guarded_formats: Vec::new(),
        half_by_variable: half_rounds.values().any(|&r| r == super::rounding::Rounds::ByVariable),
        half_rounds,
        round_half_var: None,
        harness,
        code,
        code_var: None,
        code_space: false,
        plan,
        space: super::task::Space::Memory,
        task: super::task::Vars::new(opts),
        table_cbv,
        table_cbv_slots,
        buffer_modes: if opts.stage == ShaderStage::Mesh
            && opts.target.gfx == super::HostGfx::Gfx12
            && opts.wave64
            && opts.target.native_lanes()
            && !opts.target.nvidia_shapes
            && !opts.full_buffers
            && !opts.strip_custom_ext_for_validation
            && plain_build
            && opts.card_check.is_none()
            && opts.card_range.is_none()
            && quad_derivatives.is_none()
            && !rq.is_active()
            && !cfg.uses_dynamic_vgprs
        {
            super::buffer_modes::analyze_mesh(cfg)
        } else {
            super::buffer_modes::analyze(cfg, opts.wave64)
        },
        w64_pair_sync_fn: None,
        w64_lds_in: if w64_plan.needs_lds_sync {
            super::wave64::compute_lds_hazards(cfg, opts.wave64).1
        } else {
            Vec::new()
        },
        w64_lds_written: false,
        w64_lds_read: false,
        w64: super::wave64::Wave64Vars::new(w64_plan, w64_uniform_rfl, w64_local_ballots),
        pending_rfl: Vec::new(),
        coop_inline_depth: 0,
        w64_local_half: false,
        w64_local_scc64: HashSet::new(),
        w64_guarded_waterfalls: HashSet::new(),
        w64_local_vcc_branches: HashSet::new(),
        w64_deferred_rfl: None,
        w64_hoist: None,
        w64_hoist_flags: Vec::new(),
        rq,
        rq_vars: Vec::new(),
        rq_inited_vars: Vec::new(),
        rq_merge_sel_vars: Vec::new(),
        rq_cur_block: None,
        rq_cb_orig_block: None,
        rq_cb_commit_capture: None,
        rq_cb_cand_tri_var: None,
        last_block: None,
    };

    if ctx.table_cbv.slot_count > 0 {
        let native = ctx.native_buffers();
        if native {
            let uvec4_ty = ctx.b.ty_uvec4();
            let zero_desc = ctx.b.const_null(uvec4_ty);
            for _ in 0..ctx.table_cbv.slot_count {
                let desc_var = ctx.b.local_var_init(uvec4_ty, zero_desc);
                ctx.table_cbv_slots.push(TableCbvSlot::Native { desc_var });
            }
        } else {
            let u64_ty = ctx.b.ty_u64();
            let u32_ty = ctx.b.ty_u32();
            let zero64 = ctx.b.const_u64(0);
            let zero32 = ctx.b.const_u32(0);
            for _ in 0..ctx.table_cbv.slot_count {
                let base_var = ctx.b.local_var_init(u64_ty, zero64);
                let limit_var = ctx.b.local_var_init(u32_ty, zero32);
                ctx.table_cbv_slots.push(TableCbvSlot::Software { base_var, limit_var });
            }
        }
    }

    if cfg.uses_dynamic_vgprs {
        let u32_ty = ctx.b.ty_u32();
        let arr_ty = ctx.b.ty_array(u32_ty, ctx.vgpr_array_len);
        let zero_arr = ctx.b.const_null(arr_ty);
        ctx.vgpr_array_var = Some(ctx.b.local_var_init(arr_ty, zero_arr));
    }

    let entry_label = ctx.b.alloc_id();
    ctx.b.enter_entry_block(entry_label);

    ctx.w64_init_entry();

    let native_lanes = plain_build
        && opts.target.native_lanes()
        && !ctx.w64.active()
        && !ctx.rq.is_active();
    let plan = (!ctx.w64.plan.coop_barrier).then(|| {
        if native_lanes && opts.stage == ShaderStage::Compute {
            cfg.plan_with_returns()
        } else {
            cfg.plan()
        }
    });
    let mesh = match &plan {
        Some(CfgPlan::Structured(Region::Seq(items)))
            if native_lanes && ctx.ngg() && ctx.wave64 && !ctx.nvidia_shapes =>
        {
            super::task::mesh_plan(cfg, items, opts)
        }
        _ => None,
    };
    if opts.mesh_rows && (!matches!(mesh.as_ref().and_then(|p| p.counts), Some(Counts::Exact(_)))
        || opts.target.uniform_mesh_outputs || opts.mesh_statistics || ctx.harness.is_some())
    {
        return Err(SpirvError::Lowering("mesh grid needs exact output counts".into()));
    }
    if ctx.harness.is_some() {
        ctx.harness_init();
    } else {
        if opts.stage == ShaderStage::Mesh && opts.target.emulate_mesh {
            let (clip, cull) = ctx.mesh_distances();
            let link = pixel_link(opts);
            let mut param_slots = ((opts.vs_out_config >> 1 & 0x1f) + 1 + (opts.vs_out_config >> 8 & 0x1f)).clamp(1, 32);
            for inst in cfg.blocks.iter().flat_map(|b| &b.insts) {
                if inst.encoding == Encoding::Exp
                    && let Fields::Exp { target: t @ 32..=63, .. } = inst.fields(opts.wave64)
                {
                    param_slots = param_slots.max((u32::from(t - 32) + 1).min(32));
                }
            }
            if let Some(ref l) = link {
                param_slots = param_slots.max((l.prim_at + l.prims).min(32));
                for &[lo, hi] in l.halves.values() {
                    param_slots = param_slots.max((lo.max(hi) + 1).min(32));
                }
                for &loc in l.splits.values() {
                    param_slots = param_slots.max((loc + 1).min(32));
                }
                for &[lo, hi] in l.half_splits.values() {
                    param_slots = param_slots.max((lo.max(hi) + 1).min(32));
                }
            }
            ctx.mesh_fallback = Some(super::mesh_fallback::MeshFallbackLayout::new(
                opts.mesh_max_vertices,
                opts.mesh_max_primitives,
                opts.mesh_topology,
                clip,
                cull,
                param_slots,
            ));
        }
        ctx.init_stage_inputs()?;
        if ctx.ngg() && !matches!(mesh.as_ref().and_then(|p| p.counts), Some(Counts::Exact(_))) {
            ctx.init_ngg_outputs();
        }
        if super::task::fed_mesh(opts) {
            ctx.skip_unlaunched();
        }
    }
    if cfg.modifies_exec {
        ctx.exec_in = super::execflow::analyze_with_masks(
            cfg,
            opts.wave64,
            opts.stage == ShaderStage::Pixel,
            (opts.dispatch_threads && opts.stage == ShaderStage::Compute)
                || super::whole_waves(opts).is_some(),
            ctx.rq,
            ctx.native_compute_readfirstlane(),
        );
    }
    if ctx.flush_f32 {
        ctx.fp_clean = super::fp_clean::analyze(
            cfg,
            &ctx.exec_in,
            opts,
            ctx.harness.is_some(),
            ctx.rq,
            !ctx.ps_plan.centroid_selects.is_empty(),
        );
    }
    if ctx.can_clobber_dead_vgprs() {
        ctx.vgpr_live_in = super::execflow::vgpr_live_in(
            cfg,
            &ctx.exec_in,
            opts.wave64,
            opts.stage == ShaderStage::Pixel,
            ctx.rq,
        );
    }
    // `compute_block_unmasked_vgprs` asks which VGPRs are live out of a block.
    if ctx.nvidia_shapes {
        let (_, vgpr_out) = cfg.compute_vgpr_liveness(
            opts.wave64,
            opts.stage == ShaderStage::Pixel,
            &ctx.exec_in,
            |b, vgpr| {
                let mut sgpr = [false; 128];
                let mut scc = false;
                ctx.rq
                    .collect_block_reads(b, opts.wave64, &mut sgpr, vgpr, &mut scc);
            },
        );
        if cfg.modifies_exec && !cfg.uses_dynamic_vgprs {
            ctx.vgpr_obs_out = cfg.compute_vgpr_inactive_obs(
                opts.wave64,
                opts.stage == ShaderStage::Pixel,
                &ctx.exec_in,
                &vgpr_out,
                ctx.rq,
            );
        }
        ctx.vgpr_live_out = vgpr_out;
        if nvidia_shapes && !ctx.rq.is_active() {
            let (_, s_out, _, scc_out) = cfg.compute_sgpr_liveness(opts.wave64, |_, _, _| {});
            ctx.sgpr_live_out = s_out;
            ctx.scc_live_out = scc_out;
        }
    }

    if opts.target.uniform_mesh_outputs || ctx.mesh_fallback.is_some() {
        ctx.init_mesh_outputs_uniform();
    }

    if let Some(plan) = plan {
        match plan {
            CfgPlan::SingleBlock => {
                ctx.lower_block_body(&cfg.blocks[0])?;
                ctx.emit_epilogue_return();
            }
            CfgPlan::Structured(region) => {
                let ended = match (mesh, &region) {
                    (Some(plan), Region::Seq(items)) => ctx.lower_ngg_mesh(items, plan)?,
                    _ if opts.stage == ShaderStage::Compute
                        && ctx.w64.active()
                        && !ctx.rq.is_active()
                        && ctx.harness.is_none()
                        && ctx.opts.probe.is_none() =>
                    {
                        ctx.lower_structured_paired_w64(&region)?
                    }
                    _ => ctx.lower_region(&region)?,
                };
                if !ended {
                    ctx.emit_epilogue_return();
                }
            }
            CfgPlan::StateMachine => {
                ctx.lower_state_machine()?;
            }
        }
    } else {
        if ctx.rq.is_active() {
            return Err(SpirvError::Lowering(
                "ray queries under Wave64::Paired with coop_barrier are not supported yet (#996)"
                    .into(),
            ));
        }
        if let Some(uniform_plan) = ctx.plan_uniform_w64_mesh() {
            super::wave64::uniform_w64_census(|c| c.path = "uniform_w64");
            ctx.lower_uniform_w64_mesh(&uniform_plan)?;
        } else if let Some(masked_plan) = ctx.plan_masked_w64_compute() {
            super::wave64::uniform_w64_census(|c| {
                c.path = "masked_w64_compute";
                c.refused = "";
            });
            ctx.lower_masked_w64_compute(&masked_plan)?;
        } else {
            super::wave64::uniform_w64_census(|c| c.path = "coop_state_machine");
            ctx.lower_coop_state_machine()?;
        }
    }

    let uses_raw_desc = ctx.uses_raw_desc;
    let uses_bvh64 = ctx.uses_bvh64;
    let uses_demote = ctx.uses_demote;
    let lds_dwords_final = ctx.lds_dwords;
    let harness_points = ctx.harness.as_ref().map(|h| h.points.clone()).unwrap_or_default();
    let indexed_lit_raw = std::mem::take(&mut ctx.indexed_literal_samplers);
    let words = if opts.stage == ShaderStage::Amplification && ctx.harness.is_none() {
        let body = ctx.b.take_body();
        ctx.invalidate_cache();
        // the prologue and epilogue are the wrapper's, which has no prelude
        ctx.b.set_hoisting(false);
        let lane = ctx.load_local_invocation_index();
        ctx.task.prologue(&mut ctx.b, lane);
        let before = ctx.b.take_body();
        let lane = ctx.load_local_invocation_index();
        ctx.task.epilogue(&mut ctx.b, lane);
        let after = ctx.b.take_body();
        ctx.b.set_hoisting(true);
        ctx.b.put_body(body);
        ctx.b.finish_called(entry_label, before, after)
    } else {
        ctx.b.finish(entry_label)
    };
    // the value word of each spec constant, found in the finished module: the passes in `finish`
    // drop words ahead of the types, so no offset taken while emitting would still hold
    let mut value_at = std::collections::HashMap::new();
    let mut at = 5;
    while value_at.len() < indexed_lit_raw.len() && at < words.len() {
        if words[at] & 0xffff == OP_SPEC_CONSTANT {
            value_at.insert(words[at + 2], at + 3);
        }
        at += (words[at] >> 16) as usize;
    }
    let mesh_fallback = ctx.mesh_fallback;
    let literal_samplers = indexed_lit_raw
        .into_iter()
        .map(|(ssharp, compare, id)| super::LiteralSamplerSlot { ssharp, compare, word_offset: value_at[&id] })
        .collect();
    if std::env::var_os("PENGVIN_VARMAP_DUMP").is_some_and(|v| !v.is_empty() && v != "0") {
        let mut words_bytes: Vec<u8> = Vec::with_capacity(words.len() * 4);
        for w in &words {
            words_bytes.extend_from_slice(&w.to_le_bytes());
        }
        let prog_id = super::program_id(&words_bytes);
        let gcn_id = super::program_id(&ctx.plan.program);
        if std::env::var_os("PENGVIN_SPV_DUMP_DIR").is_some_and(|v| !v.is_empty() && v != "0") {
            let only = std::env::var("PENGVIN_SPV_DUMP_ONLY").unwrap_or_default();
            let matches = only.split(',').filter(|s| !s.trim().is_empty()).any(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).map(|w| w == prog_id).unwrap_or(false));
            if only.is_empty() || matches {
                let dir = std::env::var("PENGVIN_SPV_DUMP_DIR").unwrap_or_default();
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{prog_id:08x}.spv")), &words_bytes);
            }
        }
        let mut entries: Vec<(String, u32)> =
            ctx.cache.iter().map(|(k, v)| (format!("{k:?}"), *v)).collect();
        entries.sort();
        for (reg, var) in &entries {
            eprintln!("VARMAP stage={:?} entry={} prog={:08x} gcn={:08x} cache {reg} var={var}", opts.stage, opts.entry_point, prog_id, gcn_id);
        }
        for (i, var) in ctx.vgpr_vars.iter().enumerate() {
            if let Some(var) = var {
                eprintln!("VARMAP stage={:?} entry={} prog={:08x} gcn={:08x} vgpr_vars V{i} var={var}", opts.stage, opts.entry_point, prog_id, gcn_id);
            }
        }
        for (i, var) in ctx.sgpr_vars.iter().enumerate() {
            if let Some(var) = var {
                eprintln!("VARMAP stage={:?} entry={} prog={:08x} gcn={:08x} sgpr_vars S{i} var={var}", opts.stage, opts.entry_point, prog_id, gcn_id);
            }
        }
        eprintln!(
            "VARMAP stage={:?} entry={} prog={:08x} gcn={:08x} END cache={} vgpr_vars={} sgpr_vars={}",
            opts.stage,
            opts.entry_point,
            prog_id,
            gcn_id,
            entries.len(),
            ctx.vgpr_vars.iter().filter(|v| v.is_some()).count(),
            ctx.sgpr_vars.iter().filter(|v| v.is_some()).count()
        );
    }

    Ok(CompiledShader {
        stage: opts.stage,
        words,
        entry_point: opts.entry_point.clone(),
        workgroup_size: wg,
        lds_dwords: lds_dwords_final,
        uses_raw_desc,
        uses_bvh64,
        uses_demote,
        wave64: opts.wave64,
        harness_points,
        literal_samplers,
        mesh_fallback,
    })
}

const DEPTH_BEFORE_SHADER: u32 = 1 << 12;

fn single_entry_block(region: &Region) -> Option<usize> {
    match region {
        Region::Block(b) | Region::End(b) => Some(*b),
        Region::If { header, .. } => Some(*header),
        Region::Seq(items) => items.first().and_then(single_entry_block),
        Region::Loop(body) => single_entry_block(body),
        Region::Dispatch(_) | Region::Break | Region::Continue | Region::Return | Region::Exit(_) => None,
    }
}

fn collect_region_blocks(region: &Region, out: &mut Vec<usize>) {
    match region {
        Region::Block(b) | Region::End(b) => out.push(*b),
        Region::If { header, then_body, else_body, .. } => {
            out.push(*header);
            collect_region_blocks(then_body, out);
            if let Some(eb) = else_body {
                collect_region_blocks(eb, out);
            }
        }
        Region::Seq(items) | Region::Dispatch(items) => {
            for item in items {
                collect_region_blocks(item, out);
            }
        }
        Region::Loop(body) => collect_region_blocks(body, out),
        Region::Break | Region::Continue | Region::Return | Region::Exit(_) => {}
    }
}

pub(super) fn inst_writes_any_vgpr(inst: &Instruction, wave64: bool, needed: &[bool; 256]) -> bool {
    let name = inst.name().unwrap_or("");
    if name.starts_with("v_movrel") || name.starts_with("v_swaprel") || name.starts_with("s_set_gpr_idx") {
        return true;
    }
    let touches = |op: &Operand| -> bool {
        if let Operand::Vector { reg, dwords } = *op {
            for k in 0..dwords.max(1) {
                let r = usize::from(reg) + usize::from(k);
                if r < 256 && needed[r] {
                    return true;
                }
            }
        }
        false
    };
    match inst.fields(wave64) {
        Fields::Valu(v) => {
            v.dst.as_ref().is_some_and(touches)
                || (name == "v_swap_b32" && v.src.iter().any(touches))
        }
        Fields::Vintrp { dst, .. } => touches(&dst),
        Fields::Ds { dst, .. } | Fields::Flat { dst, .. } => dst.as_ref().is_some_and(touches),
        Fields::Buffer { data, .. } => data.as_ref().is_some_and(touches),
        Fields::Image { data, .. } => touches(&data),
        Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } | Fields::Exp { .. } => false,
    }
}

fn inst_modifies_exec(inst: &Instruction, wave64: bool) -> bool {
    let name = inst.name().unwrap_or("");
    if name.starts_with("v_cmpx_") || name.contains("saveexec") || name.contains("wrexec") {
        return true;
    }
    let fields = inst.fields(wave64);
    let mut read = [false; 128];
    let mut written = [false; 128];
    super::cfg::collect_sgpr_rw(&fields, name, &mut read, &mut written);
    written[126] || written[127]
}

pub(crate) fn hoist_output_exports(
    insts: &[Instruction],
    wave64: bool,
    mesh_outputs_set: bool,
) -> Option<Vec<Instruction>> {
    let has_hoistable = insts.iter().any(|i| {
        i.encoding == Encoding::Exp
            && matches!(i.fields(wave64), Fields::Exp { target: 12..=14 | 32..=63, .. })
    });
    if !has_hoistable || insts.len() < 2 {
        return None;
    }
    let mut out = insts.to_vec();
    let mut moved = false;
    for idx in 1..out.len() {
        if out[idx].encoding != Encoding::Exp {
            continue;
        }
        let Fields::Exp { target, src, .. } = out[idx].fields(wave64) else {
            continue;
        };
        if !matches!(target, 12..=14 | 32..=63) {
            continue;
        }
        let mut needed = [false; 256];
        for op in src.iter().flatten() {
            if let Operand::Vector { reg, dwords } = *op {
                for k in 0..dwords.max(1) {
                    let r = usize::from(reg) + usize::from(k);
                    if r < 256 {
                        needed[r] = true;
                    }
                }
            }
        }
        let mut dest = idx;
        while dest > 0 {
            let prev = &out[dest - 1];
            let prev_name = prev.name().unwrap_or("");
            let is_barrier = prev_name == "s_barrier"
                || prev_name == "s_endpgm"
                || (!mesh_outputs_set && prev_name.starts_with("s_sendmsg"))
                || inst_modifies_exec(prev, wave64)
                || inst_writes_any_vgpr(prev, wave64, &needed)
                || (prev.encoding == Encoding::Exp
                    && matches!(prev.fields(wave64), Fields::Exp { target: t, .. } if t == target));
            if is_barrier {
                break;
            }
            dest -= 1;
        }
        if dest < idx {
            let exp_inst = out.remove(idx);
            out.insert(dest, exp_inst);
            moved = true;
        }
    }
    moved.then_some(out)
}

impl<'a> LoweringCtx<'a> {
    pub fn invalidate_cache(&mut self) {
        debug_assert!(
            self.pending_rfl.is_empty(),
            "pending_rfl must be flushed before crossing a block boundary"
        );
        self.cache.clear();
        self.mbcnt_low = None;
        self.sbuffer_vsharp_cache.clear();
        self.flushed_f32.clear();
        self.active_subgroup_mask = None;
    }

    #[inline]
    pub(crate) fn lane_bool_elision_enabled(&self) -> bool {
        self.nvidia_shapes
            && self.harness.is_none()
            && self.opts.probe.is_none()
            && !self.rq.is_active()
            && !(self.w64.active() && self.w64_yield_splits_blocks())
    }

    #[inline]
    pub(crate) fn can_use_exec_lane_bool(&self) -> bool {
        self.cfg.modifies_exec
            || (self.opts.stage != ShaderStage::Pixel
                && !self.opts.dispatch_threads
                && super::whole_waves(self.opts).is_none())
    }

    #[inline]
    pub(crate) fn w64_yield_splits_blocks(&self) -> bool {
        self.w64.coop.is_some() || self.w64_hoist.is_some()
    }

    #[inline]
    pub(crate) fn can_propagate_dom_cache(&self) -> bool {
        self.nvidia_shapes && !self.w64_yield_splits_blocks()
    }

    #[inline]
    pub(crate) fn push_written_track(&mut self) {
        self.written_track.push(WrittenRegs::default());
    }

    #[inline]
    pub(crate) fn pop_written_track(&mut self) -> WrittenRegs {
        let w = self.written_track.pop().unwrap_or_default();
        if let Some(parent) = self.written_track.last_mut() {
            parent.union_with(&w);
        }
        w
    }

    pub(crate) fn restore_dom_cache(&mut self, mut saved: HashMap<RegKey, u32>, written: &WrittenRegs) {
        let exec_written = written.has_sgpr(126) || written.has_sgpr(127);
        saved.retain(|k, _| match *k {
            // S44..47 excluded too (hair audit 2026-12-13): s44 is dual-use
            // (exec-save temp, then sampler-state constants before
            // image_sample) — never resurrect pre-write sampler words.
            RegKey::S(c) => !written.has_sgpr(c) && c != 126 && c != 127 && !(44..=47).contains(&c),
            RegKey::V(r) => !written.has_vgpr(r),
            RegKey::Scc => !written.scc,
            // Never resurrect exec state across a guarded region (B36/B1 fix):
            // a reset+cmpx inside the region invalidates the saved lane bit
            // even when this region's own writes don't touch exec.
            RegKey::ExecLane => false,
        });
        let _ = exec_written;
        self.cache = saved;
        self.sbuffer_vsharp_cache.clear();
        self.flushed_f32.clear();
    }

    pub(crate) fn half_rounds(&self) -> super::rounding::Rounds {
        self.half_rounds_at(self.at as usize)
    }

    pub(crate) fn half_rounds_at(&self, offset: usize) -> super::rounding::Rounds {
        self.half_rounds.get(&offset).copied().unwrap_or(super::rounding::Rounds::Host)
    }

    pub(crate) fn round_half_var(&mut self) -> u32 {
        if let Some(v) = self.round_half_var {
            return v;
        }
        let u32_ty = self.b.ty_u32();
        let start = self.b.const_u32(u32::from(self.opts.float_mode >> 2 & 3));
        let v = self.b.local_var_init(u32_ty, start);
        self.round_half_var = Some(v);
        v
    }

    pub(crate) fn emit_epilogue_return(&mut self) {
        if self.harness.is_some() {
            self.harness_finish();
            return;
        }
        self.b.ret();
    }

    pub fn sgpr_var(&mut self, code: u8) -> u32 {
        let idx = (code & 0x7F) as usize;
        if let Some(id) = self.sgpr_vars[idx] {
            return id;
        }
        let u32_ty = self.b.ty_u32();
        let init = if code == 126 || (code == 127 && self.wave64) {
            self.b.const_u32(0xFFFF_FFFF)
        } else {
            self.b.const_u32(0)
        };
        let id = self.b.local_var_init(u32_ty, init);
        self.sgpr_vars[idx] = Some(id);
        id
    }

    pub fn read_sgpr(&mut self, code: u8) -> u32 {
        if code == NULL {
            return self.b.const_u32(0);
        }
        if code == 127 && !self.wave64 {
            return self.b.const_u32(0);
        }
        // Run40 Sketch A2 (0904 audit): env-gated fresh exec-src reload -
        // bypass dom-cache for exec_lo so merges cannot resurrect stale masks.
        if code == 126
            && std::env::var_os("PENGVIN_EXECSRC_FRESH").is_some_and(|v| !v.is_empty() && v != "0")
        {
            self.cache.remove(&RegKey::ExecLane);
            let var = self.sgpr_var(code);
            let u32_ty = self.b.ty_u32();
            let val = self.b.load(u32_ty, var);
            self.cache.insert(RegKey::S(code & 0x7F), val);
            return val;
        }
        let key = RegKey::S(code & 0x7F);
        if let Some(&v) = self.cache.get(&key) {
            return v;
        }
        let var = self.sgpr_var(code);
        let u32_ty = self.b.ty_u32();
        let val = self.b.load(u32_ty, var);
        self.cache.insert(key, val);
        val
    }

    pub fn write_sgpr(&mut self, code: u8, val: u32) {
        if code == NULL || code > 127 || (code == 127 && !self.wave64) {
            return;
        }
        let c = code & 0x7F;
        if !self.pending_rfl.is_empty() {
            if c >= 126 {
                self.flush_pending_rfl();
            } else {
                self.pending_rfl.retain(|&(d, _)| d != c);
            }
        }
        if self.in_region {
            match self.region_ballots.get(&val) {
                Some(&(var, half, is_local)) => {
                    self.region_pending.insert(c, (var, half, is_local, false));
                }
                None => self.region_unmapped = Some(code),
            }
        }
        self.lane_bool_cache.remove(&c);
        if self.wave64 && c > 0 {
            self.lane_bool_cache.remove(&(c - 1));
        }
        if let Some(top) = self.written_track.last_mut() {
            top.set_sgpr(c);
        }
        let var = self.sgpr_var(code);
        self.b.store(var, val);
        self.cache.insert(RegKey::S(c), val);
        for plan in &mut self.guarded_formats {
            if plan.word == c {
                plan.value = None;
            }
        }
        if c >= 126 {
            self.cache.remove(&RegKey::ExecLane);
        }
        if self.tracks_vertex_origin[usize::from(c)] {
            let zero = self.b.const_u64(0);
            let origin = self.vertex_origin_var(code);
            self.b.store(origin, zero);
        }
    }

    pub(crate) fn defer_w64_readfirstlane(&mut self, code: u8, src0: u32) -> bool {
        if self.in_region
            || self.w64_yield_splits_blocks()
            || self.harness.is_some()
            || self.opts.probe.is_some()
            || self.rq_cb_commit_capture.is_some()
            || self.rq_cb_orig_block.is_some()
            || self.rq_cur_block.is_none()
            || self.w64.plan.scalar_stride <= 1
            || code == NULL
            || code >= 126
        {
            return false;
        }
        let c = code & 0x7F;
        if self.tracks_vertex_origin[usize::from(c)] {
            return false;
        }
        self.pending_rfl.retain(|&(d, _)| d != c);
        if self.pending_rfl.len() >= self.w64.plan.scalar_stride as usize {
            self.flush_pending_rfl();
        }
        self.cache.remove(&RegKey::S(c));
        if let Some(top) = self.written_track.last_mut() {
            top.set_sgpr(c);
        }
        self.pending_rfl.push((c, src0));
        true
    }

    pub(crate) fn flush_pending_rfl(&mut self) {
        if self.pending_rfl.is_empty() {
            return;
        }
        self.close_fused_group();
        let pending = std::mem::take(&mut self.pending_rfl);
        let _tally = super::op_tally::op("v_readfirstlane_b32");
        if pending.len() == 1 {
            let (code, src0) = pending[0];
            let val = self.w64_readfirstlane(src0);
            self.write_sgpr(code, val);
        } else {
            let srcs: Vec<u32> = pending.iter().map(|&(_, s)| s).collect();
            let vals = self.w64_readfirstlane_batch(&srcs);
            for (&(code, _), val) in pending.iter().zip(vals) {
                self.write_sgpr(code, val);
            }
        }
    }

    pub(crate) fn vertex_table_pointer(&mut self) -> u32 {
        let u32_ty = self.b.ty_u32();
        let pc_var = self.b.push_constants_var();
        let ptr = self.b.ty_ptr(SC_PUSH_CONSTANT, u32_ty);
        let c0 = self.b.const_u32(0);
        let mut regs = [0; 2];
        for (k, dst) in regs.iter_mut().enumerate() {
            let index = self.b.const_u32(self.opts.user_sgpr_base + k as u32);
            let at = self.b.access_chain(ptr, pc_var, &[c0, index]);
            *dst = self.b.load(u32_ty, at);
        }
        self.pack_u64(regs[0], regs[1])
    }

    fn vertex_origin_var(&mut self, code: u8) -> u32 {
        let index = usize::from(code & 0x7f);
        if let Some(id) = self.vertex_origins[index] {
            return id;
        }
        let ty = self.b.ty_u64();
        let zero = self.b.const_u64(0);
        let var = self.b.local_var_init(ty, zero);
        self.vertex_origins[index] = Some(var);
        var
    }

    pub(crate) fn vertex_sgpr_loaded_word(&mut self, code: u8, base: u32, k: usize) {
        if self.tracks_vertex_origin[usize::from(code & 0x7f)] && code != NULL {
            let address = self.word_address(base, k);
            let var = self.vertex_origin_var(code);
            self.b.store(var, address);
        }
    }

    pub(crate) fn vertex_sgpr_origin(&mut self, code: u8) -> u32 {
        let ty = self.b.ty_u64();
        let var = self.vertex_origin_var(code);
        self.b.load(ty, var)
    }

    pub(crate) fn vertex_extent_load(&mut self, address: u32) -> u32 {
        let ty = self.b.ty_u32();
        let ptr = self.title_ptr(address, ty, 4, 4);
        self.b.load_aligned(ty, ptr, 4)
    }

    pub fn read_sgpr64(&mut self, code: u8) -> u32 {
        let lo = self.read_sgpr(code);
        let hi = self.read_sgpr(code.saturating_add(1));
        self.pack_u64(lo, hi)
    }

    pub fn write_sgpr64(&mut self, code: u8, val_u64: u32) {
        let (lo, hi) = self.unpack_u64(val_u64);
        self.write_sgpr(code, lo);
        self.write_sgpr(code.saturating_add(1), hi);
    }

    pub fn read_scc(&mut self) -> u32 {
        if let Some(&v) = self.cache.get(&RegKey::Scc) {
            return v;
        }
        let bool_ty = self.b.ty_bool();
        let val = self.b.load(bool_ty, self.scc_var);
        self.cache.insert(RegKey::Scc, val);
        val
    }

    pub fn write_scc(&mut self, val_bool: u32) {
        if let Some(top) = self.written_track.last_mut() {
            top.set_scc();
        }
        self.b.store(self.scc_var, val_bool);
        self.cache.insert(RegKey::Scc, val_bool);
    }

    fn can_clobber_dead_vgprs(&self) -> bool {
        self.harness.is_none()
            && !self.cfg.uses_dynamic_vgprs
            && self.opts.probe.is_none()
    }

    fn invariant_format(&mut self, body: &Region) -> Option<([usize; 2], u8, super::mem::TypedVSharp)> {
        if self.opts.stage != ShaderStage::Compute
            || self.opts.target.gfx != super::HostGfx::Gfx12
            || !self.opts.target.native_lanes()
            || self.wave64
            || !self.native_buffers()
            || self.quads
            || self.rq.is_active()
            || self.cfg.uses_dynamic_vgprs
            || self.harness.is_some()
            || self.opts.probe.is_some()
            || self.opts.card_check.is_some()
            || self.opts.card_range.is_some()
        {
            return None;
        }
        let head = &self.cfg.blocks[single_entry_block(body)?];
        let pair = head
            .insts
            .windows(2)
            .find(|pair| pair.iter().all(|i| i.name() == Some("buffer_load_format_xyz")))?;
        let resource = |inst: &Instruction| match inst.fields(false) {
            Fields::Buffer {
                rsrc: Operand::Scalar { code: r @ 0..=100, dwords: 4 },
                soffset: Operand::Const(128),
                offset: 0,
                offen: false,
                idxen: true,
                format: None,
                lds: false,
                tfe: false,
                cache,
                ..
            } if cache == Default::default() && self.buffer_modes.get(&inst.offset).is_none_or(|m| m.format.is_none()) => Some(r),
            _ => None,
        };
        let r = resource(&pair[0])?;
        if resource(&pair[1])? != r {
            return None;
        }
        let sites = [pair[0].offset, pair[1].offset];
        if r % 4 != 0 || self.cfg.blocks.iter().flat_map(|b| &b.insts).any(|i| {
            i.name() == Some("buffer_load_format_xyz") && !sites.contains(&i.offset)
        }) {
            return None;
        }
        let mut blocks = Vec::new();
        collect_region_blocks(body, &mut blocks);
        let mut writes = [false; 128];
        let mut reads = [false; 128];
        for block in blocks {
            for inst in &self.cfg.blocks[block].insts {
                let name = inst.name()?;
                if name.starts_with("s_movrel") || name.starts_with("s_set_gpr_idx") {
                    return None;
                }
                super::cfg::collect_sgpr_rw(&inst.fields(false), name, &mut reads, &mut writes);
            }
        }
        if writes[usize::from(r)..usize::from(r) + 4].contains(&true) {
            return None;
        }
        let word = self.read_sgpr(r + 3);
        Some((sites, r, self.native_typed_vsharp(word, None, false, 3)))
    }

    pub(crate) fn clobber_dead_loop_vgprs(&mut self, body: &Region) {
        if !self.can_clobber_dead_vgprs() {
            return;
        }
        let Some(head) = single_entry_block(body) else {
            return;
        };
        let Some(&live) = self.vgpr_live_in.get(head) else {
            return;
        };
        let mut blocks = Vec::new();
        collect_region_blocks(body, &mut blocks);
        let mut touched = super::execflow::VgprSet::default();
        let wave64 = self.wave64;
        for b in blocks {
            for inst in &self.cfg.blocks[b].insts {
                let fields = inst.fields(wave64);
                let mut add = |op: &Operand| {
                    if let Operand::Vector { reg, dwords } = *op {
                        for k in 0..dwords.max(1) {
                            if let Some(r) = reg.checked_add(k) {
                                touched.insert(r);
                            }
                        }
                    }
                };
                match &fields {
                    Fields::Valu(v) => {
                        if let Some(d) = &v.dst {
                            add(d);
                        }
                    }
                    Fields::Vintrp { dst, .. } => add(dst),
                    Fields::Ds { dst: Some(d), .. } | Fields::Flat { dst: Some(d), .. } => add(d),
                    Fields::Buffer { data: Some(d), .. } => add(d),
                    Fields::Image { data, .. } => add(data),
                    _ => {}
                }
            }
        }
        let u32_ty = self.b.ty_u32();
        let mut undef = None;
        for reg in (0..self.cfg.max_vgpr.min(256)).map(|r| r as u8) {
            if !touched.contains(reg)
                || live.contains(reg)
                || self.is_shared_vgpr(reg)
                || self.lane_regs.contains_key(&reg)
            {
                continue;
            }
            let u = *undef.get_or_insert_with(|| self.b.undef(u32_ty));
            let var = self.vgpr_var(reg);
            self.b.store(var, u);
        }
    }

    fn vgpr_var(&mut self, reg: u8) -> u32 {
        let idx = reg as usize;
        if let Some(id) = self.vgpr_vars[idx] {
            return id;
        }
        let u32_ty = self.b.ty_u32();
        let live_entry = !self.can_clobber_dead_vgprs()
            || self.vgpr_live_in.first().is_none_or(|s| s.contains(reg));
        let id = if live_entry {
            let zero = self.b.const_u32(0);
            self.b.local_var_init(u32_ty, zero)
        } else {
            self.b.local_var(u32_ty)
        };
        self.vgpr_vars[idx] = Some(id);
        id
    }

    pub fn read_vgpr(&mut self, reg: u8) -> u32 {
        if let Some(ptr) = self.shared_vgpr_slot(reg) {
            let u32_ty = self.b.ty_u32();
            return self.b.load(u32_ty, ptr);
        }
        let key = RegKey::V(reg);
        if let Some(&v) = self.cache.get(&key) {
            return v;
        }
        let u32_ty = self.b.ty_u32();
        let val = if let Some(arr) = self.vgpr_array_var {
            let clamped = (u32::from(reg)).min(self.vgpr_array_len.saturating_sub(1));
            let idx_c = self.b.const_u32(clamped);
            let ptr_ty = self.b.ty_ptr(SC_FUNCTION, u32_ty);
            let ptr = self.b.access_chain(ptr_ty, arr, &[idx_c]);
            self.b.load(u32_ty, ptr)
        } else {
            let var = self.vgpr_var(reg);
            self.b.load(u32_ty, var)
        };
        self.cache.insert(key, val);
        val
    }

    pub fn write_vgpr_raw(&mut self, reg: u8, val: u32) {
        if let Some(top) = self.written_track.last_mut() {
            top.set_vgpr(reg);
        }
        let u32_ty = self.b.ty_u32();
        if let Some(arr) = self.vgpr_array_var {
            let clamped = (u32::from(reg)).min(self.vgpr_array_len.saturating_sub(1));
            let idx_c = self.b.const_u32(clamped);
            let ptr_ty = self.b.ty_ptr(SC_FUNCTION, u32_ty);
            let ptr = self.b.access_chain(ptr_ty, arr, &[idx_c]);
            self.b.store(ptr, val);
        } else {
            let var = self.vgpr_var(reg);
            self.b.store(var, val);
        }
        self.cache.insert(RegKey::V(reg), val);
    }

    #[inline]
    pub(super) fn vgpr_is_unmasked(&self, reg: u8) -> bool {
        self.unmasked_vgprs.is_some_and(|bits| {
            let idx = usize::from(reg);
            (bits[idx >> 6] >> (idx & 63)) & 1 != 0
        })
    }

    pub fn write_vgpr(&mut self, reg: u8, val: u32) {
        if let Some(ptr) = self.shared_vgpr_slot(reg) {
            self.store_shared_vgpr(ptr, val);
            return;
        }
        if self.is_shared_vgpr(reg) {
            self.write_shared_vgpr(reg, val);
            return;
        }
        if (!self.cfg.modifies_exec || self.exec_all || self.vgpr_is_unmasked(reg))
            && self.lane_gate.is_none()
        {
            self.write_vgpr_raw(reg, val);
            return;
        }
        let old = self.read_vgpr(reg);
        let mut active = self.exec_active();
        if let Some(gate) = self.lane_gate {
            let bool_ty = self.b.ty_bool();
            active = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[active, gate]);
        }
        let u32_ty = self.b.ty_u32();
        let merged = self.b.select(u32_ty, active, val, old);
        self.write_vgpr_raw(reg, merged);
    }

    pub(crate) fn is_shared_vgpr(&self, reg: u8) -> bool {
        self.wave64 && self.opts.vgprs != 0 && u16::from(reg) >= self.opts.vgprs
    }

    fn shared_in_memory(&self) -> bool {
        self.wave64
            && self.opts.vgprs != 0
            && self.opts.stage == ShaderStage::Compute
            && self.harness.is_none()
    }

    fn shared_vgpr_rows(&self) -> u32 {
        (self.vgpr_array_len.max(u32::from(self.opts.vgprs) + 1)) - u32::from(self.opts.vgprs)
    }

    fn shared_vgpr_slot(&mut self, reg: u8) -> Option<u32> {
        if !self.shared_in_memory() || !self.is_shared_vgpr(reg) {
            return None;
        }
        let rows = self.shared_vgpr_rows();
        let which = (u32::from(reg) - u32::from(self.opts.vgprs)).min(rows - 1);
        let which = self.b.const_u32(which);
        Some(self.shared_vgpr_row(which))
    }

    fn shared_vgpr_row(&mut self, which: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let regs = self.shared_vgpr_rows();
        let var = match self.shared_vgpr_var {
            Some(v) => v,
            None => {
                let threads: u32 = self.opts.workgroup_size.iter().map(|&t| t.max(1)).product();
                let waves = threads.div_ceil(64);
                let arr_ty = self.b.ty_array(u32_ty, waves * regs * 32);
                let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, arr_ty);
                let v = self.b.global_var(ptr_ty, SC_WORKGROUP);
                self.b.name(v, "shared_vgprs");
                self.b.add_interface_var(v);
                self.shared_vgpr_var = Some(v);
                v
            }
        };
        let wave = self.subgroup_id();
        let lane = self.subgroup_local_id();
        let c31 = self.b.const_u32(31);
        let c32 = self.b.const_u32(32);
        let regs_c = self.b.const_u32(regs);
        let row = self.b.emit_res(OP_I_MUL, u32_ty, &[wave, regs_c]);
        let row = self.b.emit_res(OP_I_ADD, u32_ty, &[row, which]);
        let row = self.b.emit_res(OP_I_MUL, u32_ty, &[row, c32]);
        let column = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c31]);
        let idx = self.b.emit_res(OP_I_ADD, u32_ty, &[row, column]);
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);
        self.b.access_chain(ptr_ty, var, &[idx])
    }

    fn writing_lanes(&mut self) -> Option<u32> {
        let bool_ty = self.b.ty_bool();
        let mut active = (self.cfg.modifies_exec && !self.exec_all).then(|| self.exec_active());
        if let Some(gate) = self.lane_gate {
            active = Some(match active {
                Some(on) => self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[on, gate]),
                None => gate,
            });
        }
        active
    }

    fn store_shared_vgpr(&mut self, ptr: u32, val: u32) {
        let active = self.writing_lanes();
        self.store_shared_vgpr_from(ptr, val, active);
    }

    fn store_shared_vgpr_from(&mut self, ptr: u32, val: u32, active: Option<u32>) {
        let bool_ty = self.b.ty_bool();
        let lane = self.subgroup_local_id();
        let c32 = self.b.const_u32(32);
        let high = self
            .b
            .emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[lane, c32]);
        let low = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[high]);
        for half in [low, high] {
            let writes = match active {
                Some(on) => self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[on, half]),
                None => half,
            };
            let then_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(writes, then_lbl, merge_lbl);
            self.b.label(then_lbl);
            self.b.store(ptr, val);
            self.b.branch(merge_lbl);
            self.b.label(merge_lbl);
            let scope = self.b.const_u32(SCOPE_SUBGROUP);
            let sem = self
                .b
                .const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
            self.b.emit(OP_MEMORY_BARRIER, &[scope, sem]);
        }
        self.invalidate_cache();
    }

    fn write_shared_vgpr(&mut self, reg: u8, val: u32) {
        let active = self.writing_lanes();
        let old = self.read_vgpr(reg);
        let merged = self.mirror_shared_write(val, old, active);
        self.write_vgpr_raw(reg, merged);
    }

    fn mirror_shared_write(&mut self, val: u32, old: u32, active: Option<u32>) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_SHUFFLE);
        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(1);
        let writes = active.map_or(one, |on| self.b.select(u32_ty, on, one, zero));
        let lane = self.subgroup_local_id();
        let c31 = self.b.const_u32(31);
        let c32 = self.b.const_u32(32);
        let low = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c31]);
        let high = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[lane, c32]);
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let [low_val, low_on, high_val, high_on] =
            [(val, low), (writes, low), (val, high), (writes, high)].map(|(x, from)| {
                self.b
                    .emit_res(OP_GROUP_NON_UNIFORM_SHUFFLE, u32_ty, &[scope, x, from])
            });
        let low_on = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[low_on, zero]);
        let high_on = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[high_on, zero]);
        let kept = self.b.select(u32_ty, low_on, low_val, old);
        self.b.select(u32_ty, high_on, high_val, kept)
    }

    pub(crate) fn write_shared_lane(&mut self, reg: u8, target_lane: u32, val: u32) {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let lane = self.subgroup_local_id();
        if let Some(ptr) = self.shared_vgpr_slot(reg) {
            let is_target = self.b.emit_res(OP_I_EQUAL, bool_ty, &[lane, target_lane]);
            self.store_shared_vgpr_from(ptr, val, Some(is_target));
            return;
        }
        let c31 = self.b.const_u32(31);
        let column = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c31]);
        let target_column = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[target_lane, c31]);
        let hit = self.b.emit_res(OP_I_EQUAL, bool_ty, &[column, target_column]);
        let old = self.read_vgpr(reg);
        let res = self.b.select(u32_ty, hit, val, old);
        self.write_vgpr_raw(reg, res);
    }

    fn dynamic_vgpr_ptr(&mut self, base_reg: u8, offset_u32: u32) -> (u32, u32, u32) {
        let arr = self.vgpr_array_var.expect("relative moves allocate a VGPR array");
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        let base_c = self.b.const_u32(u32::from(base_reg));
        let limit = self.b.const_u32(self.vgpr_array_len.saturating_sub(u32::from(base_reg)));
        let inside = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[offset_u32, limit]);
        let idx = self.b.emit_res(OP_I_ADD, u32_ty, &[base_c, offset_u32]);
        let zero = self.b.const_u32(0);
        let idx = self.b.select(u32_ty, inside, idx, zero);
        let ptr_ty = self.b.ty_ptr(SC_FUNCTION, u32_ty);
        (self.b.access_chain(ptr_ty, arr, &[idx]), inside, idx)
    }

    fn relative_reaches_shared(&self) -> bool {
        self.wave64 && self.opts.vgprs != 0 && self.vgpr_array_len > u32::from(self.opts.vgprs)
    }

    fn relative_shared(&mut self, inside: u32, idx: u32) -> (u32, u32) {
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        let base = self.b.const_u32(u32::from(self.opts.vgprs));
        let past = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[idx, base]);
        let shared = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[inside, past]);
        let from_base = self.b.emit_res(OP_I_SUB, u32_ty, &[idx, base]);
        let zero = self.b.const_u32(0);
        (shared, self.b.select(u32_ty, shared, from_base, zero))
    }

    fn load_dynamic(&mut self, ptr: u32, inside: u32, idx: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let private = self.b.load(u32_ty, ptr);
        if !self.relative_reaches_shared() || !self.shared_in_memory() {
            return private;
        }
        let (shared, which) = self.relative_shared(inside, idx);
        let slot = self.shared_vgpr_row(which);
        let row = self.b.load(u32_ty, slot);
        self.b.select(u32_ty, shared, row, private)
    }

    pub fn read_vgpr_dynamic(&mut self, base_reg: u8, offset_u32: u32) -> u32 {
        let (ptr, inside, idx) = self.dynamic_vgpr_ptr(base_reg, offset_u32);
        self.load_dynamic(ptr, inside, idx)
    }

    pub fn write_vgpr_dynamic(&mut self, base_reg: u8, offset_u32: u32, val: u32) {
        let (ptr, inside, idx) = self.dynamic_vgpr_ptr(base_reg, offset_u32);
        self.store_dynamic(ptr, inside, idx, val);
    }

    fn store_dynamic(&mut self, ptr: u32, inside: u32, idx: u32, val: u32) {
        if !self.relative_reaches_shared() {
            self.store_relative_vgpr(ptr, inside, val);
            return;
        }
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        let (shared, which) = self.relative_shared(inside, idx);
        let lanes = self.writing_lanes();
        let writes_shared = match lanes {
            Some(on) => self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[on, shared]),
            None => shared,
        };
        if self.shared_in_memory() {
            let private = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[shared]);
            let private = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[inside, private]);
            self.store_relative_vgpr(ptr, private, val);
            let slot = self.shared_vgpr_row(which);
            self.store_shared_vgpr_from(slot, val, Some(writes_shared));
            return;
        }
        let old = self.b.load(u32_ty, ptr);
        let mirrored = self.mirror_shared_write(val, old, Some(writes_shared));
        let mut active = inside;
        if let Some(on) = lanes {
            active = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[active, on]);
        }
        let private = self.b.select(u32_ty, active, val, old);
        let merged = self.b.select(u32_ty, shared, mirrored, private);
        self.b.store(ptr, merged);
        if let Some(top) = self.written_track.last_mut() {
            top.set_all_vgprs();
        }
        self.cache.retain(|k, _| !matches!(k, RegKey::V(_)));
    }

    fn store_relative_vgpr(&mut self, ptr: u32, inside: u32, val: u32) {
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        let mut active = inside;
        if self.cfg.modifies_exec && !self.exec_all {
            let exec = self.exec_active();
            active = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[active, exec]);
        }
        if let Some(gate) = self.lane_gate {
            active = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[active, gate]);
        }
        let old = self.b.load(u32_ty, ptr);
        let merged = self.b.select(u32_ty, active, val, old);
        self.b.store(ptr, merged);
        if let Some(top) = self.written_track.last_mut() {
            top.set_all_vgprs();
        }
        self.cache.retain(|k, _| !matches!(k, RegKey::V(_)));
    }

    pub fn swap_vgprs_dynamic(&mut self, dst: u8, dst_offset: u32, src: u8, src_offset: u32) {
        let (a, a_inside, a_idx) = self.dynamic_vgpr_ptr(dst, dst_offset);
        let (b, b_inside, b_idx) = self.dynamic_vgpr_ptr(src, src_offset);
        let bool_ty = self.b.ty_bool();
        let inside = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[a_inside, b_inside]);
        let a_val = self.load_dynamic(a, a_inside, a_idx);
        let b_val = self.load_dynamic(b, b_inside, b_idx);
        self.store_dynamic(a, inside, a_idx, b_val);
        self.store_dynamic(b, inside, b_idx, a_val);
    }

    pub fn pack_u64(&mut self, lo: u32, hi: u32) -> u32 {
        let u64_ty = self.b.ty_u64();
        let uvec2_ty = self.b.ty_uvec2();
        let pair = self.b.composite_construct(uvec2_ty, &[lo, hi]);
        self.b.bitcast(u64_ty, pair)
    }

    pub fn unpack_u64(&mut self, val_u64: u32) -> (u32, u32) {
        let u32_ty = self.b.ty_u32();
        let uvec2_ty = self.b.ty_uvec2();
        let pair = self.b.bitcast(uvec2_ty, val_u64);
        let lo = self.b.composite_extract(u32_ty, pair, 0);
        let hi = self.b.composite_extract(u32_ty, pair, 1);
        (lo, hi)
    }

    pub fn hw_subgroup_local_id(&mut self) -> u32 {
        let var = if let Some(v) = self.subgroup_local_id_var {
            v
        } else {
            self.b.add_capability(CAP_GROUP_NON_UNIFORM);
            let u32_ty = self.b.ty_u32();
            let ptr_ty = self.b.ty_ptr(SC_INPUT, u32_ty);
            let v = self.b.global_var(ptr_ty, SC_INPUT);
            self.b
                .decorate(v, DEC_BUILTIN, &[BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID]);
            if self.opts.stage == ShaderStage::Pixel && self.harness.is_none() {
                self.b.decorate(v, DEC_FLAT, &[]);
            }
            self.b.add_interface_var(v);
            self.subgroup_local_id_var = Some(v);
            v
        };
        let u32_ty = self.b.ty_u32();
        self.b.load(u32_ty, var)
    }

    pub fn subgroup_local_id(&mut self) -> u32 {
        if self.w64.active() {
            return self.w64_lane_id();
        }
        self.hw_subgroup_local_id()
    }

    pub(super) fn plain_scalar_load(&self, offset: usize) -> bool {
        !self.code.reads(offset)
            && self.plan.space(offset) == super::task::Space::Memory
            && !self.table_cbv.desc_loads.contains_key(&offset)
            && !self.table_cbv.buffer_loads.contains_key(&offset)
            && self.task.meshlet.as_ref().is_none_or(|m| m.words(offset).is_none())
    }

    pub(super) fn title_space(&self) -> bool {
        self.space == super::task::Space::Memory && !self.code_space
    }

    fn cache_single_exec_lane(&mut self) {
        let lo = self.read_sgpr(126);
        let hi = self.read_sgpr(127);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
        let mask = self.pack_u64(lo, hi);
        let one = self.b.const_u64(1);
        let u64_ty = self.b.ty_u64();
        let below = self.b.emit_res(OP_I_SUB, u64_ty, &[mask, one]);
        let (lo, hi) = self.unpack_u64(below);
        let zero = self.b.const_u32(0);
        let ty = self.b.ty_uvec4();
        let bits = self.b.composite_construct(ty, &[lo, hi, zero, zero]);
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let ty = self.b.ty_u32();
        let first = self.b.emit_res(
            OP_GROUP_NON_UNIFORM_BALLOT_BIT_COUNT,
            ty,
            &[scope, GROUP_OPERATION_REDUCE, bits],
        );
        let lane = self.subgroup_local_id();
        let ty = self.b.ty_bool();
        let active = self.b.emit_res(OP_I_EQUAL, ty, &[lane, first]);
        self.cache.insert(RegKey::ExecLane, active);
    }

    pub fn exec_active(&mut self) -> u32 {
        if !self.cfg.modifies_exec || self.exec_all {
            return self.b.const_bool(true);
        }
        if let Some(&v) = self.cache.get(&RegKey::ExecLane) {
            return v;
        }
        let lo = self.read_sgpr(126);
        let hi = if self.wave64 {
            self.read_sgpr(127)
        } else {
            self.b.const_u32(0)
        };
        let v = self.lane_bit_from_mask(lo, hi);
        self.cache.insert(RegKey::ExecLane, v);
        v
    }

    fn alloc_region_coop_var_pair(&mut self, idx: usize) -> (u32, u32) {
        if let Some(&pair) = self.region_coop_vars.get(idx) {
            return pair;
        }
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        let pair = (
            self.b.local_var_init(u32_ty, zero),
            self.b.local_var_init(u32_ty, zero),
        );
        self.region_coop_vars.push(pair);
        pair
    }

    fn alloc_region_coop_pred_var(&mut self, idx: usize) -> u32 {
        if let Some(&var) = self.region_coop_pred_vars.get(idx) {
            return var;
        }
        let bool_ty = self.b.ty_bool();
        let f = self.b.const_bool(false);
        let var = self.b.local_var_init(bool_ty, f);
        self.region_coop_pred_vars.push(var);
        var
    }

    pub(crate) fn ballot_w64_local(&mut self, pred_bool: u32, mask_exec: bool) -> (u32, u32) {
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        let eff = if mask_exec && self.cfg.modifies_exec {
            let act = self.exec_active();
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[pred_bool, act])
        } else {
            pred_bool
        };
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
        let uvec4_ty = self.b.ty_uvec4();
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let ballot = self
            .b
            .emit_res(OP_GROUP_NON_UNIFORM_BALLOT, uvec4_ty, &[scope, eff]);
        let hw_lo = self.b.composite_extract(u32_ty, ballot, 0);
        let zero = self.b.const_u32(0);
        let lid = self.load_local_invocation_index();
        let c32 = self.b.const_u32(32);
        let hi_bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lid, c32]);
        let is_hi = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[hi_bit, zero]);
        let lo = self.b.select(u32_ty, is_hi, zero, hw_lo);
        let hi = self.b.select(u32_ty, is_hi, hw_lo, zero);
        (lo, hi)
    }

    pub fn ballot_lane_bool(&mut self, pred_bool: u32, mask_exec: bool) -> (u32, u32) {
        if self.w64.active() {
            let bool_ty = self.b.ty_bool();
            let u32_ty = self.b.ty_u32();
            let is_local =
                self.w64_local_half || self.w64.local_ballots.contains(&(self.at as usize));
            if self.in_region && mask_exec {
                let zero = self.b.const_u32(0);
                let lo = self.b.emit_res(OP_COPY_OBJECT, u32_ty, &[zero]);
                let hi = self.b.emit_res(OP_COPY_OBJECT, u32_ty, &[zero]);
                self.region_ballots.insert(lo, (pred_bool, 0, is_local));
                self.region_ballots.insert(hi, (pred_bool, 1, is_local));
                return (lo, hi);
            }
            if is_local {
                return self.ballot_w64_local(pred_bool, mask_exec);
            }
            let eff = if mask_exec && self.cfg.modifies_exec {
                let act = self.exec_active();
                self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[pred_bool, act])
            } else {
                pred_bool
            };
            return self.w64_ballot(eff);
        }
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        if self.nvidia_shapes && self.in_region && mask_exec {
            let zero = self.b.const_u32(0);
            let lo = self.b.emit_res(OP_COPY_OBJECT, u32_ty, &[zero]);
            let hi = if self.wave64 {
                self.b.emit_res(OP_COPY_OBJECT, u32_ty, &[zero])
            } else {
                zero
            };
            self.region_ballots.insert(lo, (pred_bool, 0, false));
            if self.wave64 {
                self.region_ballots.insert(hi, (pred_bool, 1, false));
            }
            return (lo, hi);
        }
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
        let eff = if mask_exec && self.cfg.modifies_exec {
            let act = self.exec_active();
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[pred_bool, act])
        } else {
            pred_bool
        };
        let uvec4_ty = self.b.ty_uvec4();
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let ballot = self
            .b
            .emit_res(OP_GROUP_NON_UNIFORM_BALLOT, uvec4_ty, &[scope, eff]);
        let lo = self.b.composite_extract(u32_ty, ballot, 0);
        let hi = if self.wave64 {
            self.b.composite_extract(u32_ty, ballot, 1)
        } else {
            self.b.const_u32(0)
        };
        if self.in_region && mask_exec {
            self.region_ballots.insert(lo, (pred_bool, 0, false));
            if self.wave64 {
                self.region_ballots.insert(hi, (pred_bool, 1, false));
            }
        }
        (lo, hi)
    }

    pub(crate) fn write_lane_mask(&mut self, code: u8, pred_bool: u32, is_scalar_uniform: bool) {
        if code == NULL || code > 127 || (code == 127 && !self.wave64) {
            return;
        }
        let c = code & 0x7F;
        let bool_ty = self.b.ty_bool();
        let eff_for_cache = |ctx: &mut Self| -> u32 {
            if ctx.in_region || !ctx.cfg.modifies_exec || ctx.exec_all {
                pred_bool
            } else {
                let act = ctx.exec_active();
                ctx.b.emit_res(OP_LOGICAL_AND, bool_ty, &[pred_bool, act])
            }
        };
        if self.nvidia_shapes {
            match self.cur_lane_bool_mode {
                LaneBoolMode::LocalOnly => {
                    let eff = eff_for_cache(self);
                    if self.in_region {
                        self.region_pending.remove(&c);
                        self.region_local_killed.push(c);
                        if self.wave64 {
                            let c1 = c.saturating_add(1) & 0x7F;
                            self.region_pending.remove(&c1);
                            self.region_local_killed.push(c1);
                        }
                    }
                    if self.wave64 && c > 0 {
                        self.lane_bool_cache.remove(&(c - 1));
                    }
                    if self.wave64 {
                        self.lane_bool_cache.remove(&(c.saturating_add(1) & 0x7F));
                    }
                    self.lane_bool_cache.insert(c, eff);
                    return;
                }
                LaneBoolMode::RegionPhiOnly if self.in_region => {
                    self.region_pending.insert(c, (pred_bool, 0, true, true));
                    if self.wave64 {
                        self.region_pending
                            .insert(c.saturating_add(1) & 0x7F, (pred_bool, 1, true, true));
                    }
                    if self.wave64 && c > 0 {
                        self.lane_bool_cache.remove(&(c - 1));
                    }
                    if self.wave64 {
                        self.lane_bool_cache.remove(&(c.saturating_add(1) & 0x7F));
                    }
                    self.lane_bool_cache.insert(c, pred_bool);
                    return;
                }
                _ => {}
            }
        }
        let u32_ty = self.b.ty_u32();
        let (lo, hi) = if is_scalar_uniform {
            let zero = self.b.const_u32(0);
            let exec_lo = self.read_sgpr(126);
            let exec_hi = if self.wave64 {
                self.read_sgpr(127)
            } else {
                zero
            };
            (
                self.b.select(u32_ty, pred_bool, exec_lo, zero),
                self.b.select(u32_ty, pred_bool, exec_hi, zero),
            )
        } else {
            self.ballot_lane_bool(pred_bool, true)
        };
        self.write_sgpr(code, lo);
        if self.wave64 {
            self.write_sgpr(code.saturating_add(1), hi);
        }
        if self.lane_bool_pass_active {
            let eff = eff_for_cache(self);
            self.lane_bool_cache.insert(c, eff);
        }
    }

    pub fn lane_bit_from_mask(&mut self, lo: u32, hi: u32) -> u32 {
        if self.w64.active() {
            return self.w64_lane_bit_from_mask(lo, hi);
        }
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
        let uvec4_ty = self.b.ty_uvec4();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let hi = if self.wave64 { hi } else { zero };
        let mask = self.b.composite_construct(uvec4_ty, &[lo, hi, zero, zero]);
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        self.b
            .emit_res(OP_GROUP_NON_UNIFORM_INVERSE_BALLOT, bool_ty, &[scope, mask])
    }

    /// Returns whether the hardware subgroup lane `hw_index` (in the current 32-lane half under
    /// `Wave64::Paired`, or `0..63` under `Wave64::Native`) is active in `EXEC`, or `None` when
    /// `EXEC` is known all-active.
    pub(crate) fn exec_bit_of_hw_lane(&mut self, hw_index: u32) -> Option<u32> {
        if !self.cfg.modifies_exec || self.exec_all {
            return None;
        }
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let lo = self.read_sgpr(126);
        let c31 = self.b.const_u32(31);
        let word = if self.wave64 {
            let hi = self.read_sgpr(127);
            let c32 = self.b.const_u32(32);
            let upper = if self.w64.active() {
                let v_lane = self.w64_lane_id();
                self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[v_lane, c32])
            } else {
                self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[hw_index, c32])
            };
            self.b.select(u32_ty, upper, hi, lo)
        } else {
            lo
        };
        let shift = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[hw_index, c31]);
        let bit = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[word, shift]);
        let one = self.b.const_u32(1);
        let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bit, one]);
        let zero = self.b.const_u32(0);
        Some(self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[bit, zero]))
    }

    pub fn emit_guarded<F>(&mut self, body: F)
    where
        F: FnOnce(&mut Self),
    {
        if !self.cfg.modifies_exec || self.exec_all {
            body(self);
            return;
        }
        let active = self.exec_active();
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        let dom = self.can_propagate_dom_cache();
        let saved = dom.then(|| self.cache.clone());
        self.b.selection_merge_lanes(merge_lbl);
        self.b.branch_cond(active, then_lbl, merge_lbl);
        self.b.label(then_lbl);
        if let Some(ref s) = saved {
            self.cache = s.clone();
            self.sbuffer_vsharp_cache.clear();
            self.flushed_f32.clear();
            self.push_written_track();
        } else {
            self.invalidate_cache();
        }
        body(self);
        self.b.branch(merge_lbl);
        self.b.label(merge_lbl);
        if let Some(s) = saved {
            let written = self.pop_written_track();
            self.restore_dom_cache(s, &written);
        } else {
            self.invalidate_cache();
        }
    }

    pub fn read_op_u32(&mut self, op: &Operand) -> u32 {
        match *op {
            Operand::Scalar { code, .. } => self.read_sgpr(code),
            Operand::Vector { reg, .. } => self.read_vgpr(reg),
            Operand::Literal(x) => self.b.const_u32(x),
            Operand::Const(c) => match c {
                251 => {
                    let z = self.is_reg_mask_zero(106);
                    let u32_ty = self.b.ty_u32();
                    let one = self.b.const_u32(1);
                    let zero = self.b.const_u32(0);
                    self.b.select(u32_ty, z, one, zero)
                }
                252 => {
                    let z = self.is_reg_mask_zero(126);
                    let u32_ty = self.b.ty_u32();
                    let one = self.b.const_u32(1);
                    let zero = self.b.const_u32(0);
                    self.b.select(u32_ty, z, one, zero)
                }
                253 => {
                    let scc = self.read_scc();
                    let u32_ty = self.b.ty_u32();
                    let one = self.b.const_u32(1);
                    let zero = self.b.const_u32(0);
                    self.b.select(u32_ty, scc, one, zero)
                }
                _ => self.b.const_u32(inline_const(c).unwrap_or(0)),
            },
            Operand::Attr { .. } => self.b.const_u32(0),
        }
    }

    pub fn read_op_u64(&mut self, op: &Operand) -> u32 {
        match *op {
            Operand::Scalar { code, dwords } => {
                if dwords >= 2 {
                    self.read_sgpr64(code)
                } else {
                    let lo = self.read_sgpr(code);
                    let zero = self.b.const_u32(0);
                    self.pack_u64(lo, zero)
                }
            }
            Operand::Vector { reg, dwords } => {
                let lo = self.read_vgpr(reg);
                let hi = if dwords >= 2 {
                    self.read_vgpr(reg.saturating_add(1))
                } else {
                    self.b.const_u32(0)
                };
                self.pack_u64(lo, hi)
            }
            Operand::Literal(x) => {
                // GFX10 64-bit literal: zero-extended for integer/mask, shifted for f64 (handled separately for f64)
                self.b.const_u64(u64::from(x))
            }
            Operand::Const(c) => match c {
                128..=192 => self.b.const_u64(u64::from(c) - 128),
                193..=208 => self.b.const_u64((192 - i64::from(c)) as u64),
                240 => self.b.const_u64(0.5_f64.to_bits()),
                241 => self.b.const_u64((-0.5_f64).to_bits()),
                242 => self.b.const_u64(1.0_f64.to_bits()),
                243 => self.b.const_u64((-1.0_f64).to_bits()),
                244 => self.b.const_u64(2.0_f64.to_bits()),
                245 => self.b.const_u64((-2.0_f64).to_bits()),
                246 => self.b.const_u64(4.0_f64.to_bits()),
                247 => self.b.const_u64((-4.0_f64).to_bits()),
                248 => self.b.const_u64(0x3fc4_5f30_6dc9_c882),
                _ => {
                    let lo = self.read_op_u32(op);
                    let u64_ty = self.b.ty_u64();
                    self.b.emit_res(OP_U_CONVERT, u64_ty, &[lo])
                }
            },
            Operand::Attr { .. } => self.b.const_u64(0),
        }
    }

    pub fn read_op_i64(&mut self, op: &Operand) -> u32 {
        match *op {
            Operand::Literal(x) => self.b.const_u64(i64::from(x as i32) as u64),
            _ => self.read_op_u64(op),
        }
    }

    /// Reads an operand as a 64-bit float (`f64`): GFX10 32-bit literal occupies the HIGH 32 bits of f64!
    pub fn read_op_f64(&mut self, op: &Operand) -> u32 {
        let f64_ty = self.b.ty_f64();
        match *op {
            Operand::Literal(x) => {
                let bits = u64::from(x) << 32;
                self.b.const_f64_bits(bits)
            }
            _ => {
                let u = self.read_op_u64(op);
                self.b.bitcast(f64_ty, u)
            }
        }
    }

    pub fn read_op_u16(&mut self, op: &Operand, high_half: bool) -> u32 {
        let u16_ty = self.b.ty_u16();
        let u32_ty = self.b.ty_u32();
        match *op {
            Operand::Const(c) => {
                let bits: u16 = match c {
                    128..=192 => (c - 128) as u16,
                    193..=208 => (192i16 - i16::from(c)) as u16,
                    240 => 0x3800,
                    241 => 0xB800,
                    242 => 0x3C00,
                    243 => 0xBC00,
                    244 => 0x4000,
                    245 => 0xC000,
                    246 => 0x4400,
                    247 => 0xC400,
                    248 => 0x3118,
                    _ => 0,
                };
                let bits = if !high_half {
                    bits
                } else if (193..=208).contains(&c) {
                    0xFFFF
                } else {
                    0
                };
                self.b.const_u16(bits)
            }
            Operand::Literal(x) => {
                let h = if high_half { (x >> 16) as u16 } else { x as u16 };
                self.b.const_u16(h)
            }
            _ => {
                let v = self.read_op_u32(op);
                let shifted = if high_half {
                    let c16 = self.b.const_u32(16);
                    self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[v, c16])
                } else {
                    v
                };
                self.b.emit_res(OP_U_CONVERT, u16_ty, &[shifted])
            }
        }
    }

    pub(crate) fn is_reg_mask_zero_local(&mut self, base_sgpr: u8) -> u32 {
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        let lo = self.read_sgpr(base_sgpr);
        let hi = self.read_sgpr(base_sgpr.saturating_add(1));
        let lid = self.load_local_invocation_index();
        let c32 = self.b.const_u32(32);
        let hi_bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lid, c32]);
        let is_hi = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[hi_bit, zero]);
        let my_word = self.b.select(u32_ty, is_hi, hi, lo);
        self.b.emit_res(OP_I_EQUAL, bool_ty, &[my_word, zero])
    }

    pub fn is_reg_mask_zero(&mut self, base_sgpr: u8) -> u32 {
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        if self.w64_local_half && self.w64.active() && base_sgpr == 126 {
            return self.is_reg_mask_zero_local(126);
        }
        let mut v = self.read_sgpr(base_sgpr);
        if self.wave64 {
            let hi = self.read_sgpr(base_sgpr.saturating_add(1));
            v = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[v, hi]);
        }
        let zero = self.b.const_u32(0);
        self.b.emit_res(OP_I_EQUAL, bool_ty, &[v, zero])
    }

    pub(crate) fn scc_from_u64_nz(&mut self, res: u32) -> u32 {
        let bool_ty = self.b.ty_bool();
        if self.w64_local_half
            && self.w64.active()
            && self.w64_local_scc64.contains(&(self.at as usize))
        {
            let u32_ty = self.b.ty_u32();
            let zero = self.b.const_u32(0);
            let (lo, hi) = self.unpack_u64(res);
            let lid = self.load_local_invocation_index();
            let c32 = self.b.const_u32(32);
            let hi_bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lid, c32]);
            let is_hi = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[hi_bit, zero]);
            let my_word = self.b.select(u32_ty, is_hi, hi, lo);
            self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[my_word, zero])
        } else {
            let zero64 = self.b.const_u64(0);
            self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[res, zero64])
        }
    }

    pub(crate) fn frag_coord(&mut self) -> u32 {
        if let Some(v) = self.frag_coord_var {
            return v;
        }
        let vec4_ty = self.b.ty_vec4_f32();
        let v = self.builtin_input(vec4_ty, BUILTIN_FRAG_COORD);
        self.frag_coord_var = Some(v);
        v
    }

    fn demote_hidden_quad_pixels(&mut self) {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let vec4_ty = self.b.ty_vec4_f32();
        let var = self.frag_coord();
        let fc = self.b.load(vec4_ty, var);
        let one = self.b.const_u32(1);
        let mut at = [0u32; 2];
        for (c, out) in at.iter_mut().enumerate() {
            let f = self.b.composite_extract(f32_ty, fc, c as u32);
            let u = self.b.emit_res(OP_CONVERT_F_TO_U, u32_ty, &[f]);
            *out = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[u, one]);
        }
        let row = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[at[1], one]);
        let pixel = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[at[0], row]);
        let pc_var = self.b.push_constants_var();
        self.b.add_interface_var(pc_var);
        let ptr_ty = self.b.ty_ptr(SC_PUSH_CONSTANT, u32_ty);
        let c0 = self.b.const_u32(0);
        let word = self.b.const_u32(super::QUAD_HIDDEN);
        let ptr = self.b.access_chain(ptr_ty, pc_var, &[c0, word]);
        let hidden = self.b.load(u32_ty, ptr);
        let bits = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[hidden, pixel]);
        let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, one]);
        let zero = self.b.const_u32(0);
        let dead = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[bit, zero]);
        let demote_lbl = self.b.alloc_id();
        let cont_lbl = self.b.alloc_id();
        self.b.selection_merge(cont_lbl);
        self.b.branch_cond(dead, demote_lbl, cont_lbl);
        self.b.label(demote_lbl);
        self.b.add_capability(CAP_DEMOTE_TO_HELPER_INVOCATION);
        self.b.emit(OP_DEMOTE_TO_HELPER_INVOCATION, &[]);
        self.uses_demote = true;
        self.b.branch(cont_lbl);
        self.b.label(cont_lbl);
        self.invalidate_cache();
    }

    fn init_ngg_outputs(&mut self) {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let max_v = self.b.const_u32(self.opts.mesh_max_vertices.clamp(1, 256));
        let prims = self.opts.mesh_max_primitives.clamp(1, 256);
        let max_p = self.b.const_u32(prims);
        self.b.emit(OP_SET_MESH_OUTPUTS_EXT, &[max_v, max_p]);
        self.mesh_outputs_set = true;
        self.mesh_vertex_block();
        let (indices, cull) = self.mesh_prim_vars();
        let lane = self.load_local_invocation_index();
        let elem = self.mesh_prim_index_type();
        let zero = self.b.const_null(elem);
        let elem_ptr = self.b.ty_ptr(SC_OUTPUT, elem);
        let yes = self.b.const_bool(true);
        let bool_ptr = self.b.ty_ptr(SC_OUTPUT, bool_ty);
        let lanes = if self.harness.is_some() {
            if self.wave64 { 64 } else { 32 }
        } else {
            self.opts.workgroup_size.iter().map(|&n| n.max(1)).product::<u32>()
        };
        let last = self.b.const_u32(prims - 1);
        let mut base = 0;
        while base < prims {
            let slot = if base == 0 {
                lane
            } else {
                let off = self.b.const_u32(base);
                self.b.emit_res(OP_I_ADD, u32_ty, &[lane, off])
            };
            let at = if base + lanes <= prims {
                slot
            } else {
                let inside = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[slot, max_p]);
                self.b.select(u32_ty, inside, slot, last)
            };
            let index = self.b.access_chain(elem_ptr, indices, &[at]);
            self.b.store(index, zero);
            let culled = self.b.access_chain(bool_ptr, cull, &[at]);
            self.b.store(culled, yes);
            base += lanes;
        }
    }
    fn init_exec(&mut self) {
        if self.opts.stage == ShaderStage::Pixel && self.opts.target.quad_mask_word {
            self.demote_hidden_quad_pixels();
        }
        let bool_ty = self.b.ty_bool();
        let (lo, hi) = if self.w64.active()
            && !(self.opts.dispatch_threads && self.opts.stage == ShaderStage::Compute)
        {
            self.w64_initial_exec_mask()
        } else {
            let live = if self.opts.stage == ShaderStage::Pixel {
                self.b.add_capability(CAP_DEMOTE_TO_HELPER_INVOCATION);
                let helper = self.b.emit_res(OP_IS_HELPER_INVOCATION_EXT, bool_ty, &[]);
                self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[helper])
            } else if let Some(live) = self.dispatch_threads_live() {
                live
            } else {
                self.b.const_bool(true)
            };
            let live = if super::whole_waves(self.opts).is_some() {
                let index = self.load_local_invocation_index();
                let threads = self.b.const_u32(self.opts.workgroup_size.iter().map(|&t| t.max(1)).product());
                let launched = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[index, threads]);
                self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[live, launched])
            } else {
                live
            };
            self.ballot_lane_bool(live, false)
        };
        self.write_sgpr(126, lo);
        if self.wave64 {
            self.write_sgpr(127, hi);
        }
        if self.lane_regs.values().any(|r| !r.pure) {
            let u32_ty = self.b.ty_u32();
            let zero = self.b.const_u32(0);
            let lo_var = self.b.local_var_init(u32_ty, zero);
            let hi_var = self.b.local_var_init(u32_ty, zero);
            self.b.store(lo_var, lo);
            self.b.store(hi_var, hi);
            self.lane_live = Some((lo_var, hi_var));
        }
    }

    pub(crate) fn lane_live_bit(&mut self, lane: u8) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let (lo, hi) = match self.lane_live {
            Some((lo_var, hi_var)) => {
                let lo = self.b.load(u32_ty, lo_var);
                let hi = self.b.load(u32_ty, hi_var);
                (lo, hi)
            }
            None => {
                let t = self.b.const_bool(true);
                self.ballot_lane_bool(t, false)
            }
        };
        let word = if lane < 32 { lo } else { hi };
        let bit = self.b.const_u32(1u32 << (lane & 31));
        let masked = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[word, bit]);
        let zero = self.b.const_u32(0);
        self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[masked, zero])
    }

    pub(crate) fn lane_slot(&mut self, reg: u8, lane: u8) -> u32 {
        if let Some(&v) = self.lane_slots.get(&(reg, lane)) {
            return v;
        }
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        let v = self.b.local_var_init(u32_ty, zero);
        self.lane_slots.insert((reg, lane), v);
        v
    }

    fn dispatch_threads_live(&mut self) -> Option<u32> {
        if self.opts.stage != ShaderStage::Compute || !self.opts.dispatch_threads {
            return None;
        }
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let pc_var = self.b.push_constants_var();
        self.b.add_interface_var(pc_var);
        let ptr_ty = self.b.ty_ptr(SC_PUSH_CONSTANT, u32_ty);
        let c0 = self.b.const_u32(0);
        let group = self.load_workgroup_id();
        let thread = self.load_local_invocation_id();
        let mut live = None;
        for c in 0..3u32 {
            let size = self.opts.workgroup_size[c as usize];
            if size <= 1 {
                continue;
            }
            let at = self.b.const_u32(super::DISPATCH_THREADS + c);
            let ptr = self.b.access_chain(ptr_ty, pc_var, &[c0, at]);
            let count = self.b.load(u32_ty, ptr);
            let g = self.b.composite_extract(u32_ty, group, c);
            let t = self.b.composite_extract(u32_ty, thread, c);
            let size = self.b.const_u32(size);
            let first = self.b.emit_res(OP_I_MUL, u32_ty, &[g, size]);
            let at = self.b.emit_res(OP_I_ADD, u32_ty, &[first, t]);
            let within = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[at, count]);
            live = Some(match live {
                Some(l) => self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[l, within]),
                None => within,
            });
        }
        let live = live?;
        let barrier = self
            .cfg
            .blocks
            .iter()
            .any(|b| b.insts.iter().any(|i| i.name() == Some("s_barrier")));
        if !barrier && !self.w64.active() {
            self.b.add_capability(CAP_GROUP_NON_UNIFORM);
            self.b.add_capability(CAP_GROUP_NON_UNIFORM_VOTE);
            let scope = self.b.const_u32(SCOPE_SUBGROUP);
            let any = self.b.emit_res(OP_GROUP_NON_UNIFORM_ANY, bool_ty, &[scope, live]);
            let body = self.b.alloc_id();
            let leave = self.b.alloc_id();
            self.b.selection_merge(body);
            self.b.branch_cond(any, body, leave);
            self.b.label(leave);
            self.b.ret();
            self.b.label(body);
            self.invalidate_cache();
        }
        Some(live)
    }

    pub fn phys_ptr(&mut self, addr_u64: u32, elem_ty: u32, tag: u32) -> u32 {
        if self.space != super::task::Space::Memory {
            return self.task.pointer(&mut self.b, self.space, addr_u64);
        }
        let addr_u64 = if self.harness.is_some() {
            self.harness_fence(addr_u64)
        } else {
            self.title_va(addr_u64, u64::from(tag & 0xfff))
        };
        self.card_ptr(addr_u64, elem_ty, tag)
    }

    fn word_address(&mut self, addr_u64: u32, k: usize) -> u32 {
        if k == 0 {
            addr_u64
        } else {
            let u64_ty = self.b.ty_u64();
            let off = self.b.const_u64(4 * k as u64);
            self.b.emit_res(OP_I_ADD, u64_ty, &[addr_u64, off])
        }
    }

    fn span_base(&mut self, addr_u64: u32, count: usize) -> u32 {
        let bytes = 4 * count as u64;
        if self.harness.is_some() {
            return self.harness_span(addr_u64, bytes);
        }
        self.title_va(addr_u64, bytes)
    }

    pub(super) fn words_ptr(&mut self, base: u32, k: usize, n: usize, tag: u32) -> (u32, u32) {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let ty = if n == 1 { u32_ty } else { self.b.ty_vec(u32_ty, n as u32) };
        let at = if k == 0 {
            base
        } else {
            let off = self.b.const_u64(4 * k as u64);
            self.b.emit_res(OP_I_ADD, u64_ty, &[base, off])
        };
        (self.card_ptr(at, ty, tag), ty)
    }

    pub(super) fn word_chunks(count: usize) -> impl Iterator<Item = (usize, usize)> {
        (0..count).step_by(4).map(move |k| (k, (count - k).min(4)))
    }

    pub(crate) fn store_table_cbv(&mut self, slot: usize, words: &[u32]) {
        if !self.title_space() || words.len() < 3 {
            return;
        }
        let Some(&cbv_slot) = self.table_cbv_slots.get(slot) else {
            return;
        };
        let vkey = [words[0], words[1], words[2]];

        match cbv_slot {
            TableCbvSlot::Native { desc_var } => {
                let desc = self.native_scalar_vsharp(vkey[0], vkey[1], vkey[2]);
                self.b.store(desc_var, desc);
            }
            TableCbvSlot::Software { base_var, limit_var } => {
                let vsharp = self.decode_sbuffer_vsharp(vkey);
                let u32_ty = self.b.ty_u32();
                let u64_ty = self.b.ty_u64();
                let bool_ty = self.b.ty_bool();
                let bytes = self.b.emit_res(OP_U_CONVERT, u64_ty, &[vkey[2]]);
                let strided_bytes = self.pack_u64(vsharp.scaled_lo, vsharp.scaled_hi);
                let mut limit64 = self.b.select(u64_ty, vsharp.unstrided, bytes, strided_bytes);
                let most = self.b.const_u64(0xFFFF_FFFC);
                let base_va = self.pack_u64(vsharp.base_lo, vsharp.hi16);
                let stored_base = if self.reads_cannot_fault() {
                    let (arena, arena_size) = self.b.arena_and_size();
                    let zero64 = self.b.const_u64(0);
                    let in_arena = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[base_va, arena_size]);
                    let room = self.b.emit_res(OP_I_SUB, u64_ty, &[arena_size, base_va]);
                    let avail = self.b.select(u64_ty, in_arena, room, zero64);
                    limit64 = self.b.glsl(u64_ty, GLSL_U_MIN, &[limit64, avail]);
                    let base_off = self.b.select(u64_ty, in_arena, base_va, zero64);
                    self.b.emit_res(OP_I_ADD, u64_ty, &[arena, base_off])
                } else {
                    if self.harness.is_some()
                        && let Some((start, end)) = self.harness_window()
                    {
                        let zero64 = self.b.const_u64(0);
                        let ge_start =
                            self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[base_va, start]);
                        let lt_end = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[base_va, end]);
                        let in_space = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[ge_start, lt_end]);
                        let room = self.b.emit_res(OP_I_SUB, u64_ty, &[end, base_va]);
                        let avail = self.b.select(u64_ty, in_space, room, zero64);
                        limit64 = self.b.glsl(u64_ty, GLSL_U_MIN, &[limit64, avail]);
                    }
                    base_va
                };
                let clamped64 = self.b.glsl(u64_ty, GLSL_U_MIN, &[limit64, most]);
                let valid_bytes = self.b.emit_res(OP_U_CONVERT, u32_ty, &[clamped64]);
                self.b.store(base_var, stored_base);
                self.b.store(limit_var, valid_bytes);
            }
        }
    }

    pub(crate) fn load_table_cbv_words(
        &mut self,
        slot: usize,
        imm_aligned: u32,
        dwords: u8,
    ) -> Option<Vec<u32>> {
        if !self.title_space() {
            return None;
        }
        let cbv_slot = *self.table_cbv_slots.get(slot)?;
        let end_bytes = imm_aligned.checked_add(4 * u32::from(dwords))?;

        match cbv_slot {
            TableCbvSlot::Native { desc_var } => {
                let uvec4_ty = self.b.ty_uvec4();
                let desc = self.b.load(uvec4_ty, desc_var);
                let zero = self.b.const_u32(0);
                let soff = self.b.const_u32(imm_aligned);
                let mut flags = RAW_DESC_DIM_BUFFER | RAW_DESC_FLAG_SCALAR;
                if self.coherent {
                    flags |= RAW_DESC_FLAG_COHERENT;
                }
                let mut out = Vec::with_capacity(usize::from(dwords));
                for first in (0..usize::from(dwords)).step_by(4) {
                    let n = (usize::from(dwords) - first).min(4);
                    out.extend(self.native_load(flags, desc, [zero, soff, zero], 4 * first as u32, n));
                }
                Some(out)
            }
            TableCbvSlot::Software { base_var, limit_var } => {
                let u32_ty = self.b.ty_u32();
                let u64_ty = self.b.ty_u64();
                let bool_ty = self.b.ty_bool();
                let zero = self.b.const_u32(0);
                let base = self.b.load(u64_ty, base_var);
                let valid_bytes = self.b.load(u32_ty, limit_var);
                let read_only = self.scalar_cache_only && !self.coherent;
                let tag = if read_only { 4 | READ_ONLY_BLOCK } else { 4 };
                let first = if imm_aligned == 0 {
                    base
                } else {
                    let delta = self.b.const_u64(u64::from(imm_aligned));
                    self.b.emit_res(OP_I_ADD, u64_ty, &[base, delta])
                };

                if self.reads_cannot_fault() {
                    let (arena, _) = self.b.arena_and_size();
                    let mut out = Vec::with_capacity(usize::from(dwords));
                    for k in 0..u32::from(dwords) {
                        let addr = if k == 0 {
                            first
                        } else {
                            let delta = self.b.const_u64(4 * u64::from(k));
                            self.b.emit_res(OP_I_ADD, u64_ty, &[first, delta])
                        };
                        let end = self.b.const_u32(imm_aligned + 4 * (k + 1));
                        let valid =
                            self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[end, valid_bytes]);
                        let at = self.b.select(u64_ty, valid, addr, arena);
                        let ptr = self.card_ptr(at, u32_ty, tag);
                        let raw = if read_only {
                            self.b.load_aligned(u32_ty, ptr, 4)
                        } else {
                            self.memory_load(u32_ty, ptr, 4)
                        };
                        out.push(self.b.select(u32_ty, valid, raw, zero));
                    }
                    return Some(out);
                }

                let load_word = |ctx: &mut Self, at| {
                    let at = ctx.memory_va(at, 4);
                    let ptr = ctx.card_ptr(at, u32_ty, tag);
                    if read_only {
                        ctx.b.load_aligned(u32_ty, ptr, 4)
                    } else {
                        ctx.memory_load(u32_ty, ptr, 4)
                    }
                };
                let guarded_word = |ctx: &mut Self, addr, end_u32| {
                    let end = ctx.b.const_u32(end_u32);
                    let valid = ctx.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[end, valid_bytes]);
                    let before = ctx.b.current_label();
                    let read = ctx.b.alloc_id();
                    let done = ctx.b.alloc_id();
                    ctx.b.selection_merge(done);
                    ctx.b.branch_cond(valid, read, done);
                    ctx.b.label(read);
                    let raw = load_word(ctx, addr);
                    ctx.b.branch(done);
                    ctx.b.label(done);
                    ctx.b.phi(u32_ty, &[(zero, before), (raw, read)])
                };

                if dwords == 1 {
                    return Some(vec![guarded_word(self, first, end_bytes)]);
                }

                let end_all = self.b.const_u32(end_bytes);
                let whole = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[end_all, valid_bytes]);
                let wide_lbl = self.b.alloc_id();
                let partial_lbl = self.b.alloc_id();
                let done_lbl = self.b.alloc_id();
                self.b.selection_merge(done_lbl);
                self.b.branch_cond(whole, wide_lbl, partial_lbl);

                self.b.label(wide_lbl);
                let mut wide_vals = Vec::with_capacity(usize::from(dwords));
                let wide_base = self.memory_va(first, 4 * u64::from(dwords));
                for (k, n) in Self::word_chunks(usize::from(dwords)) {
                    let (ptr, ty) = self.words_ptr(wide_base, k, n, tag);
                    let val = if read_only {
                        self.b.load_aligned(ty, ptr, 4)
                    } else {
                        self.memory_load(ty, ptr, 4)
                    };
                    for j in 0..n {
                        let word = if n == 1 {
                            val
                        } else {
                            self.b.composite_extract(u32_ty, val, j as u32)
                        };
                        wide_vals.push(word);
                    }
                }
                let wide_end = self.b.current_label();
                self.b.branch(done_lbl);

                self.b.label(partial_lbl);
                let mut partial_vals = Vec::with_capacity(usize::from(dwords));
                for k in 0..u32::from(dwords - 1) {
                    let addr = if k == 0 {
                        first
                    } else {
                        let delta = self.b.const_u64(4 * u64::from(k));
                        self.b.emit_res(OP_I_ADD, u64_ty, &[first, delta])
                    };
                    partial_vals.push(guarded_word(self, addr, imm_aligned + 4 * (k + 1)));
                }
                partial_vals.push(zero);
                let partial_end = self.b.current_label();
                self.b.branch(done_lbl);

                self.b.label(done_lbl);
                let out = (0..usize::from(dwords))
                    .map(|k| self.b.phi(u32_ty, &[(wide_vals[k], wide_end), (partial_vals[k], partial_end)]))
                    .collect();
                Some(out)
            }
        }
    }

    pub(crate) fn load_words(&mut self, addr_u64: u32, count: usize, scalar: bool) -> Vec<u32> {
        if count < 2 || self.space != super::task::Space::Memory || self.code_space {
            return (0..count)
                .map(|k| {
                    let at = self.word_address(addr_u64, k);
                    if scalar { self.scalar_load_u32(at) } else { self.phys_load_u32(at) }
                })
                .collect();
        }
        let read_only = scalar && self.scalar_cache_only && !self.coherent;
        let tag = if read_only { 4 | READ_ONLY_BLOCK } else { 4 };
        let base = self.span_base(addr_u64, count);
        let u32_ty = self.b.ty_u32();
        let mut words = Vec::with_capacity(count);
        for (k, n) in Self::word_chunks(count) {
            let (ptr, ty) = self.words_ptr(base, k, n, tag);
            let value = if read_only { self.b.load_aligned(ty, ptr, 4) } else { self.memory_load(ty, ptr, 4) };
            for j in 0..n {
                let word = if n == 1 { value } else { self.b.composite_extract(u32_ty, value, j as u32) };
                words.push(word);
            }
        }
        words
    }

    pub(crate) fn store_words(&mut self, addr_u64: u32, vals: &[u32]) {
        if vals.len() < 2 || self.space != super::task::Space::Memory {
            for (k, &val) in vals.iter().enumerate() {
                let at = self.word_address(addr_u64, k);
                self.phys_store_u32(at, val);
            }
            return;
        }
        let base = self.span_base(addr_u64, vals.len());
        for (k, n) in Self::word_chunks(vals.len()) {
            let (ptr, ty) = self.words_ptr(base, k, n, 4);
            let value = if n == 1 { vals[k] } else { self.b.composite_construct(ty, &vals[k..k + n]) };
            self.memory_store(ptr, value, 4);
        }
    }

    pub fn phys_load_u8(&mut self, addr_u64: u32) -> u32 {
        let u8_ty = self.b.ty_u8();
        if self.space != super::task::Space::Memory {
            let v = self.task.load(&mut self.b, self.space, addr_u64, 1, false);
            return self.b.emit_res(OP_U_CONVERT, u8_ty, &[v]);
        }
        if self.code_space {
            let v = self.code_load(addr_u64, 1, false);
            return self.b.emit_res(OP_U_CONVERT, u8_ty, &[v]);
        }
        let ptr = self.phys_ptr(addr_u64, u8_ty, 1);
        self.memory_load(u8_ty, ptr, 1)
    }

    pub fn phys_load_u16(&mut self, addr_u64: u32) -> u32 {
        let u16_ty = self.b.ty_u16();
        if self.space != super::task::Space::Memory {
            let v = self.task.load(&mut self.b, self.space, addr_u64, 2, false);
            return self.b.emit_res(OP_U_CONVERT, u16_ty, &[v]);
        }
        if self.code_space {
            let v = self.code_load(addr_u64, 2, false);
            return self.b.emit_res(OP_U_CONVERT, u16_ty, &[v]);
        }
        let ptr = self.phys_ptr(addr_u64, u16_ty, 2);
        self.memory_load(u16_ty, ptr, 2)
    }

    pub fn phys_load_u32(&mut self, addr_u64: u32) -> u32 {
        if self.code_space {
            return self.code_load(addr_u64, 4, false);
        }
        if self.space != super::task::Space::Memory {
            return self.task.load(&mut self.b, self.space, addr_u64, 4, false);
        }
        let u32_ty = self.b.ty_u32();
        let ptr = self.phys_ptr(addr_u64, u32_ty, 4);
        self.memory_load(u32_ty, ptr, 4)
    }

    pub(super) fn memory_load(&mut self, ty: u32, ptr: u32, align: u32) -> u32 {
        if self.coherent {
            self.b.load_coherent(ty, ptr, align)
        } else {
            self.b.load_aligned(ty, ptr, align)
        }
    }

    fn memory_store(&mut self, ptr: u32, val: u32, align: u32) {
        if self.coherent {
            self.b.store_coherent(ptr, val, align);
        } else {
            self.b.store_aligned(ptr, val, align);
        }
    }

    fn code_array(&mut self) -> u32 {
        if let Some(v) = self.code_var {
            return v;
        }
        let code = self.code;
        let u32_ty = self.b.ty_u32();
        let vec_ty = self.b.ty_vec(u32_ty, 4);
        let elems: Vec<u32> = code
            .words
            .chunks(4)
            .map(|c| {
                let w: Vec<u32> = (0..4)
                    .map(|k| self.b.const_u32(c.get(k).copied().unwrap_or(0)))
                    .collect();
                self.b.const_composite(vec_ty, &w)
            })
            .collect();
        let arr_ty = self.b.ty_array(vec_ty, elems.len() as u32);
        let init = self.b.const_composite(arr_ty, &elems);
        let v = self.b.local_var_init(arr_ty, init);
        self.code_var = Some(v);
        v
    }

    fn code_dword(&mut self, idx: u32) -> u32 {
        let var = self.code_array();
        let u32_ty = self.b.ty_u32();
        let last = self.b.const_u32(self.code.words.len() as u32 - 1);
        let i = self.b.glsl(u32_ty, GLSL_U_MIN, &[idx, last]);
        let vec_ty = self.b.ty_vec(u32_ty, 4);
        let two = self.b.const_u32(2);
        let three = self.b.const_u32(3);
        let row = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[i, two]);
        let lane = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[i, three]);
        let ptr_ty = self.b.ty_ptr(SC_FUNCTION, vec_ty);
        let ptr = self.b.access_chain(ptr_ty, var, &[row]);
        let quad = self.b.load(vec_ty, ptr);
        self.b.emit_res(OP_VECTOR_EXTRACT_DYNAMIC, u32_ty, &[quad, lane])
    }

    fn code_load(&mut self, addr_u64: u32, bytes: u32, scalar: bool) -> u32 {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let base = self.b.const_u64(self.code.base as u64);
        let rel = self.b.emit_res(OP_I_SUB, u64_ty, &[addr_u64, base]);
        let rel = if scalar {
            let dword = self.b.const_u64(!3);
            self.b.emit_res(OP_BITWISE_AND, u64_ty, &[rel, dword])
        } else {
            rel
        };
        let span = 4 * self.code.words.len() as u64;
        let last = self.b.const_u64(span - u64::from(bytes));
        let inside = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[rel, last]);
        let rel32 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[rel]);
        let two = self.b.const_u32(2);
        let idx = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[rel32, two]);
        let lo = self.code_dword(idx);
        let value = if scalar {
            lo
        } else {
            let three = self.b.const_u32(3);
            let one = self.b.const_u32(1);
            let c31 = self.b.const_u32(31);
            let byte = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[rel32, three]);
            let sh = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[byte, three]);
            let next = self.b.emit_res(OP_I_ADD, u32_ty, &[idx, one]);
            let hi = self.code_dword(next);
            let lo_part = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[lo, sh]);
            let neg = self.b.emit_res(OP_I_SUB, u32_ty, &[zero, sh]);
            let back = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[neg, c31]);
            let hi_part = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[hi, back]);
            let joined = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[lo_part, hi_part]);
            let whole = self.b.emit_res(OP_I_EQUAL, bool_ty, &[byte, zero]);
            self.b.select(u32_ty, whole, lo, joined)
        };
        let value = if bytes < 4 {
            let mask = self.b.const_u32((1u32 << (8 * bytes)) - 1);
            self.b.emit_res(OP_BITWISE_AND, u32_ty, &[value, mask])
        } else {
            value
        };
        self.b.select(u32_ty, inside, value, zero)
    }

    pub fn scalar_load_u32(&mut self, addr_u64: u32) -> u32 {
        if self.code_space {
            return self.code_load(addr_u64, 4, true);
        }
        if self.space != super::task::Space::Memory {
            return self.task.load(&mut self.b, self.space, addr_u64, 4, true);
        }
        if !self.scalar_cache_only || self.coherent {
            return self.phys_load_u32(addr_u64);
        }
        let u32_ty = self.b.ty_u32();
        let ptr = self.phys_ptr(addr_u64, u32_ty, 4 | READ_ONLY_BLOCK);
        self.b.load_aligned(u32_ty, ptr, 4)
    }

    /// Whether a load of title memory can be made whatever its address: the arena takes any.
    pub(super) fn reads_cannot_fault(&self) -> bool {
        self.opts.target.addresses == super::Addresses::Rebased
            && self.harness.is_none()
            && self.title_space()
    }

    pub fn phys_store_u8(&mut self, addr_u64: u32, val_u8: u32) {
        let u8_ty = self.b.ty_u8();
        if self.space != super::task::Space::Memory {
            let u32_ty = self.b.ty_u32();
            let v = self.b.emit_res(OP_U_CONVERT, u32_ty, &[val_u8]);
            self.task.store(&mut self.b, self.space, addr_u64, 1, v);
            return;
        }
        let ptr = self.phys_ptr(addr_u64, u8_ty, 1);
        self.memory_store(ptr, val_u8, 1);
    }

    pub fn phys_store_u16(&mut self, addr_u64: u32, val_u16: u32) {
        let u16_ty = self.b.ty_u16();
        if self.space != super::task::Space::Memory {
            let u32_ty = self.b.ty_u32();
            let v = self.b.emit_res(OP_U_CONVERT, u32_ty, &[val_u16]);
            self.task.store(&mut self.b, self.space, addr_u64, 2, v);
            return;
        }
        let ptr = self.phys_ptr(addr_u64, u16_ty, 2);
        self.memory_store(ptr, val_u16, 2);
    }

    pub fn phys_store_u32(&mut self, addr_u64: u32, val_u32: u32) {
        if self.space != super::task::Space::Memory {
            self.task.store(&mut self.b, self.space, addr_u64, 4, val_u32);
            return;
        }
        let u32_ty = self.b.ty_u32();
        let ptr = self.phys_ptr(addr_u64, u32_ty, 4);
        self.memory_store(ptr, val_u32, 4);
    }

    pub fn lds_var(&mut self) -> u32 {
        if let Some(id) = self.lds_var {
            return id;
        }
        let dwords = self.lds_dwords.max(1);
        self.lds_dwords = dwords;
        let u32_ty = self.b.ty_u32();
        let arr_ty = self.b.ty_array(u32_ty, dwords + u32::from(self.lds_sink));
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, arr_ty);
        let id = self.b.global_var(ptr_ty, SC_WORKGROUP);
        self.b.name(id, "lds");
        self.b.add_interface_var(id);
        self.lds_var = Some(id);
        id
    }

    fn lds_slot(&mut self, byte_addr: u32) -> (u32, u32) {
        let lds = self.lds_var();
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let c2 = self.b.const_u32(2);
        let dword_idx = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[byte_addr, c2]);
        let total = self.b.const_u32(self.lds_dwords);
        let inside = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[dword_idx, total]);
        let outside_idx = self.b.const_u32(if self.lds_sink { self.lds_dwords } else { self.lds_dwords - 1 });
        let idx = self.b.select(u32_ty, inside, dword_idx, outside_idx);
        let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);
        (self.b.access_chain(ptr_ty, lds, &[idx]), inside)
    }

    pub fn lds_load(&mut self, byte_addr: u32) -> u32 {
        let (ptr, inside) = self.lds_slot(byte_addr);
        let u32_ty = self.b.ty_u32();
        let v = self.b.load(u32_ty, ptr);
        let zero = self.b.const_u32(0);
        self.b.select(u32_ty, inside, v, zero)
    }

    pub fn lds_access<F>(&mut self, byte_addr: u32, body: F) -> u32
    where
        F: FnOnce(&mut Self, u32) -> u32,
    {
        let (ptr, inside) = self.lds_slot(byte_addr);
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        if self.lds_sink {
            let old = body(self, ptr);
            return self.b.select(u32_ty, inside, old, zero);
        }
        let before_lbl = self.b.current_label();
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(inside, then_lbl, merge_lbl);
        self.b.label(then_lbl);
        self.invalidate_cache();
        let old = body(self, ptr);
        let then_end = self.b.current_label();
        self.b.branch(merge_lbl);
        self.b.label(merge_lbl);
        self.invalidate_cache();
        self.b.phi(u32_ty, &[(old, then_end), (zero, before_lbl)])
    }

    pub fn scratch_var(&mut self) -> u32 {
        if let Some(id) = self.scratch_var {
            return id;
        }
        let dwords = self.scratch_dwords.max(256);
        self.scratch_dwords = dwords;
        let u32_ty = self.b.ty_u32();
        let arr_ty = self.b.ty_array(u32_ty, dwords);
        let zero = self.b.const_null(arr_ty);
        let id = self.b.local_var_init(arr_ty, zero);
        self.scratch_var = Some(id);
        id
    }

    pub fn scratch_elem_ptr(&mut self, byte_addr: u32) -> u32 {
        let sc = self.scratch_var();
        let u32_ty = self.b.ty_u32();
        let c2 = self.b.const_u32(2);
        let dword_idx = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[byte_addr, c2]);
        let max_idx = self.b.const_u32(self.scratch_dwords.saturating_sub(1));
        let clamped = self.b.glsl(u32_ty, GLSL_U_MIN, &[dword_idx, max_idx]);
        let ptr_ty = self.b.ty_ptr(SC_FUNCTION, u32_ty);
        self.b.access_chain(ptr_ty, sc, &[clamped])
    }

    fn init_stage_inputs(&mut self) -> Result<(), SpirvError> {
        self.init_exec();
        let pc_var = self.b.push_constants_var();
        self.b.add_interface_var(pc_var);

        let u32_ty = self.b.ty_u32();
        let ptr_pc_u32 = self.b.ty_ptr(SC_PUSH_CONSTANT, u32_ty);
        let c0 = self.b.const_u32(0);

        let mesh_row = self.opts.mesh_rows.then(|| self.begin_mesh_grid(pc_var, ptr_pc_u32));

        let mut sys_sgprs: [Option<u8>; 4] = [None; 4];
        if matches!(self.opts.stage, ShaderStage::Compute | ShaderStage::Amplification) {
            let rsrc2 = self.opts.compute_rsrc2;
            let user_cnt = if rsrc2 != 0 {
                ((rsrc2 >> 1) & 0x1F) as u8
            } else {
                self.opts.user_sgpr_count
            };
            let mut next = user_cnt;
            if rsrc2 != 0 {
                for (slot, bit) in [7u32, 8, 9, 10].into_iter().enumerate() {
                    if (rsrc2 >> bit) & 1 != 0 {
                        sys_sgprs[slot] = Some(next);
                        next = next.saturating_add(1);
                    }
                }
            }
        }

        let base = self.opts.user_sgpr_base;
        let count = u32::from(self.opts.user_sgpr_count).min(64u32.saturating_sub(base));
        let first: u8 = if self.ngg() { 8 } else { 0 };
        for s in 0..count as u8 {
            let reg = first + s;
            if usize::from(reg) >= self.cfg.live_in_sgprs.len()
                || !self.cfg.live_in_sgprs[usize::from(reg)]
                || sys_sgprs.contains(&Some(reg))
            {
                continue;
            }
            let dword = if self.opts.stage == ShaderStage::Amplification {
                match super::task::amplification_user(reg) {
                    super::task::User::Push(d) => Some(d),
                    super::task::User::Zero => None,
                    super::task::User::Group => continue,
                }
            } else if super::task::mesh_payload_dword(self.opts, s) {
                None
            } else {
                Some(base + u32::from(s))
            };
            let val = match dword {
                Some(d) => {
                    let idx_c = if let Some(row) = mesh_row && super::MESH_ROW_WORDS.contains(&(d as usize)) {
                        let field = self.b.const_u32(d - super::MESH_ROW_WORDS.start as u32);
                        self.b.emit_res(OP_I_ADD, u32_ty, &[field, row])
                    } else {
                        self.b.const_u32(d)
                    };
                    let ptr = self.b.access_chain(ptr_pc_u32, pc_var, &[c0, idx_c]);
                    self.b.load(u32_ty, ptr)
                }
                None => c0,
            };
            self.write_sgpr(reg, val);
        }

        match self.opts.stage {
            ShaderStage::Compute => {
                if sys_sgprs[0].is_some() || sys_sgprs[1].is_some() || sys_sgprs[2].is_some() {
                    let wg_id = self.load_workgroup_id();
                    for (comp, slot) in sys_sgprs[0..3].iter().enumerate() {
                        if let Some(s) = *slot {
                            let v = self.b.composite_extract(u32_ty, wg_id, comp as u32);
                            self.write_sgpr(s, v);
                        }
                    }
                }
                if let Some(s) = sys_sgprs[3] {
                    let lid_idx = self.load_local_invocation_index();
                    let lanes = if self.wave64 { 64 } else { 32 };
                    let shift = self.b.const_u32(if self.wave64 { 6 } else { 5 });
                    let wave_idx = self
                        .b
                        .emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[lid_idx, shift]);
                    let threads = self.opts.workgroup_size.iter().map(|&t| t.max(1)).product::<u32>();
                    let waves = self.b.const_u32(threads.div_ceil(lanes) & 0x3f);
                    let c6 = self.b.const_u32(6);
                    let c20 = self.b.const_u32(20);
                    let c5 = self.b.const_u32(5);
                    let packed = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[waves, wave_idx, c6, c6]);
                    let packed = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[packed, wave_idx, c20, c5]);
                    self.write_sgpr(s, packed);
                }
                if self.cfg.read_vgprs[0] || self.cfg.read_vgprs[1] || self.cfg.read_vgprs[2] {
                    let lid = self.load_local_invocation_id();
                    for c in 0..3u8 {
                        if self.cfg.read_vgprs[c as usize] {
                            let comp = self.b.composite_extract(u32_ty, lid, u32::from(c));
                            self.write_vgpr_raw(c, comp);
                        }
                    }
                }
            }
            ShaderStage::Vertex => {
                // The console's vertex ABI: v0 the vertex index, v3 the instance index without the draw's offsets,
                // s2 the vertex offset and s3 the start instance; Vulkan's indices include them.
                let draw_param = |ctx: &mut Self, builtin: u32| -> u32 {
                    ctx.b.add_capability(CAP_DRAW_PARAMETERS);
                    let i32_ty = ctx.b.ty_i32();
                    let ptr_ty = ctx.b.ty_ptr(SC_INPUT, i32_ty);
                    let var = ctx.b.global_var(ptr_ty, SC_INPUT);
                    ctx.b.decorate(var, DEC_BUILTIN, &[builtin]);
                    ctx.b.add_interface_var(var);
                    let v = ctx.b.load(i32_ty, var);
                    let u32_ty = ctx.b.ty_u32();
                    ctx.b.bitcast(u32_ty, v)
                };
                let wants_vertex = self.cfg.read_vgprs[0] || self.cfg.live_in_sgprs[2];
                let wants_instance = self.cfg.read_vgprs[3] || self.cfg.live_in_sgprs[3];
                if wants_vertex {
                    let base_vertex = draw_param(self, BUILTIN_BASE_VERTEX);
                    if self.cfg.live_in_sgprs[2] {
                        self.write_sgpr(2, base_vertex);
                    }
                    if self.cfg.read_vgprs[0] {
                        let vi = draw_param(self, BUILTIN_VERTEX_INDEX);
                        let raw = self.b.emit_res(OP_I_SUB, u32_ty, &[vi, base_vertex]);
                        self.write_vgpr_raw(0, raw);
                    }
                }
                if wants_instance {
                    let base_instance = draw_param(self, BUILTIN_BASE_INSTANCE);
                    if self.cfg.live_in_sgprs[3] {
                        self.write_sgpr(3, base_instance);
                    }
                    if self.cfg.read_vgprs[3] {
                        let ii = draw_param(self, BUILTIN_INSTANCE_INDEX);
                        let raw = self.b.emit_res(OP_I_SUB, u32_ty, &[ii, base_instance]);
                        self.write_vgpr_raw(3, raw);
                    }
                }
            }
            ShaderStage::Pixel => self.init_ps_system_vgprs()?,
            ShaderStage::Mesh if self.ngg() => self.init_ngg_mesh(),
            ShaderStage::Amplification => {
                let group = self.linear_group();
                if let Some(s) = sys_sgprs[0] {
                    self.write_sgpr(s, group);
                }
                for s in sys_sgprs[1..3].iter().flatten() {
                    self.write_sgpr(*s, c0);
                }
                let first_group = 4u8;
                if u32::from(first_group) < count && self.cfg.live_in_sgprs[usize::from(first_group)] {
                    self.write_sgpr(first_group, group);
                }
                if let Some(s) = sys_sgprs[3] {
                    let lid_idx = self.load_local_invocation_index();
                    let lanes = if self.wave64 { 64 } else { 32 };
                    let shift = self.b.const_u32(if self.wave64 { 6 } else { 5 });
                    let wave_idx = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[lid_idx, shift]);
                    let threads = self.opts.workgroup_size.iter().map(|&t| t.max(1)).product::<u32>();
                    let waves = self.b.const_u32(threads.div_ceil(lanes) & 0x3f);
                    let c6 = self.b.const_u32(6);
                    let c20 = self.b.const_u32(20);
                    let c5 = self.b.const_u32(5);
                    let packed = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[waves, wave_idx, c6, c6]);
                    let packed = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[packed, wave_idx, c20, c5]);
                    self.write_sgpr(s, packed);
                }
                if self.cfg.read_vgprs[0] || self.cfg.read_vgprs[1] || self.cfg.read_vgprs[2] {
                    let lid = self.load_local_invocation_id();
                    for c in 0..3u8 {
                        if self.cfg.read_vgprs[c as usize] {
                            let comp = self.b.composite_extract(u32_ty, lid, u32::from(c));
                            self.write_vgpr_raw(c, comp);
                        }
                    }
                }
            }
            ShaderStage::Mesh => {
                let lid_idx = self.load_local_invocation_index();
                if self.cfg.read_vgprs[0] {
                    self.write_vgpr_raw(0, lid_idx);
                }
                if self.cfg.read_vgprs[5] {
                    let wg = self.load_workgroup_id();
                    let gx = self.b.composite_extract(u32_ty, wg, 0);
                    self.write_vgpr_raw(5, gx);
                }
                if self.cfg.live_in_sgprs[3] {
                    let shift = self.b.const_u32(if self.wave64 { 6 } else { 5 });
                    let wave_idx = self
                        .b
                        .emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[lid_idx, shift]);
                    let c24 = self.b.const_u32(24);
                    let packed = self
                        .b
                        .emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[wave_idx, c24]);
                    let old_s3 = self.read_sgpr(3);
                    let mask = self.b.const_u32(0xF0FF_FFFF);
                    let cleared = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old_s3, mask]);
                    let merged = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[cleared, packed]);
                    self.write_sgpr(3, merged);
                }
            }
            ShaderStage::Geometry | ShaderStage::Hull | ShaderStage::Domain => {}
        }
        Ok(())
    }

    fn begin_mesh_grid(&mut self, pc: u32, ptr: u32) -> u32 {
        use super::{MESH_ROW_COUNT, MESH_ROW_PREFIX, mesh_row};
        let ty = self.b.ty_u32();
        let boolean = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let [lo, hi] = [MESH_ROW_PREFIX.start, MESH_ROW_PREFIX.start + 1].map(|word| {
            let at = self.b.const_u32(word as u32);
            let p = self.b.access_chain(ptr, pc, &[zero, at]);
            self.b.load(ty, p)
        });
        let address = self.pack_u64(lo, hi);
        let blocks = [0, 4].map(|j| {
            let (p, vec) = self.words_ptr(address, j, 4, 16 | READ_ONLY_BLOCK);
            self.b.load_aligned(vec, p, 16)
        });
        let linear = self.linear_group();
        let total = self.b.composite_extract(ty, blocks[1], MESH_ROW_COUNT - 5);
        let live = self.b.emit_res(OP_U_LESS_THAN, boolean, &[linear, total]);
        let start = self.b.current_label();
        let body = self.b.alloc_id();
        let join = self.b.alloc_id();
        self.b.selection_merge(join);
        self.b.branch_cond(live, body, join);
        self.b.label(body);
        let mut base = zero;
        let mut row = self.b.const_u32(mesh_row(0).start as u32);
        for j in 0..MESH_ROW_COUNT - 1 {
            let end = self.b.composite_extract(ty, blocks[j as usize / 4], j % 4);
            let past = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, boolean, &[linear, end]);
            let at = self.b.const_u32(mesh_row(j + 1).start as u32);
            row = self.b.select(ty, past, at, row);
            base = self.b.select(ty, past, end, base);
        }
        let group = self.b.emit_res(OP_I_SUB, ty, &[linear, base]);
        self.mesh_grid = Some(MeshGrid { group, start, join });
        row
    }

    fn linear_group(&mut self) -> u32 {
        let u32_ty = self.b.ty_u32();
        let id = self.load_workgroup_id();
        let n = self.num_workgroups();
        let x = self.b.composite_extract(u32_ty, id, 0);
        let y = self.b.composite_extract(u32_ty, id, 1);
        let z = self.b.composite_extract(u32_ty, id, 2);
        let nx = self.b.composite_extract(u32_ty, n, 0);
        let ny = self.b.composite_extract(u32_ty, n, 1);
        let zy = self.b.emit_res(OP_I_MUL, u32_ty, &[z, ny]);
        let row = self.b.emit_res(OP_I_ADD, u32_ty, &[zy, y]);
        let rows = self.b.emit_res(OP_I_MUL, u32_ty, &[row, nx]);
        self.b.emit_res(OP_I_ADD, u32_ty, &[rows, x])
    }

    fn skip_unlaunched(&mut self) {
        let bool_ty = self.b.ty_bool();
        let group = self.linear_group();
        let count = self.task.launched(&mut self.b);
        let over = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[group, count]);
        let body = self.b.alloc_id();
        let leave = self.b.alloc_id();
        self.b.selection_merge(body);
        self.b.branch_cond(over, leave, body);
        self.b.label(leave);
        self.b.ret();
        self.b.label(body);
        self.invalidate_cache();
    }

    fn load_workgroup_id(&mut self) -> u32 {
        let var = if let Some(v) = self.workgroup_id_var {
            v
        } else {
            let uvec3_ty = self.b.ty_uvec3();
            let ptr_ty = self.b.ty_ptr(SC_INPUT, uvec3_ty);
            let v = self.b.global_var(ptr_ty, SC_INPUT);
            self.b.decorate(v, DEC_BUILTIN, &[BUILTIN_WORKGROUP_ID]);
            self.b.add_interface_var(v);
            self.workgroup_id_var = Some(v);
            v
        };
        let uvec3_ty = self.b.ty_uvec3();
        self.b.load(uvec3_ty, var)
    }

    fn load_local_invocation_id(&mut self) -> u32 {
        if super::flat_local_size(self.opts).is_some() {
            let u32_ty = self.b.ty_u32();
            let index = self.load_local_invocation_index();
            let [x, y, _] = self.opts.workgroup_size.map(|t| t.max(1));
            let cx = self.b.const_u32(x);
            let cxy = self.b.const_u32(x * y);
            let cy = self.b.const_u32(y);
            let lx = self.b.emit_res(OP_U_MOD, u32_ty, &[index, cx]);
            let row = self.b.emit_res(OP_U_DIV, u32_ty, &[index, cx]);
            let ly = self.b.emit_res(OP_U_MOD, u32_ty, &[row, cy]);
            let lz = self.b.emit_res(OP_U_DIV, u32_ty, &[index, cxy]);
            let uvec3_ty = self.b.ty_uvec3();
            return self.b.composite_construct(uvec3_ty, &[lx, ly, lz]);
        }
        let var = if let Some(v) = self.local_invocation_id_var {
            v
        } else {
            let uvec3_ty = self.b.ty_uvec3();
            let ptr_ty = self.b.ty_ptr(SC_INPUT, uvec3_ty);
            let v = self.b.global_var(ptr_ty, SC_INPUT);
            self.b
                .decorate(v, DEC_BUILTIN, &[BUILTIN_LOCAL_INVOCATION_ID]);
            self.b.add_interface_var(v);
            self.local_invocation_id_var = Some(v);
            v
        };
        let uvec3_ty = self.b.ty_uvec3();
        self.b.load(uvec3_ty, var)
    }

    pub fn load_local_invocation_index(&mut self) -> u32 {
        let var = if let Some(v) = self.local_invocation_index_var {
            v
        } else {
            let u32_ty = self.b.ty_u32();
            let ptr_ty = self.b.ty_ptr(SC_INPUT, u32_ty);
            let v = self.b.global_var(ptr_ty, SC_INPUT);
            self.b
                .decorate(v, DEC_BUILTIN, &[BUILTIN_LOCAL_INVOCATION_INDEX]);
            self.b.add_interface_var(v);
            self.local_invocation_index_var = Some(v);
            v
        };
        let u32_ty = self.b.ty_u32();
        self.b.load(u32_ty, var)
    }

    fn ngg(&self) -> bool {
        self.opts.stage == ShaderStage::Mesh && self.opts.ngg_es_verts != 0
    }

    fn builtin_input(&mut self, ty: u32, builtin: u32) -> u32 {
        let ptr_ty = self.b.ty_ptr(SC_INPUT, ty);
        let v = self.b.global_var(ptr_ty, SC_INPUT);
        self.b.decorate(v, DEC_BUILTIN, &[builtin]);
        self.b.add_interface_var(v);
        v
    }

    fn subgroup_id(&mut self) -> u32 {
        if self.w64.active() {
            return self.w64_wave_id();
        }
        let u32_ty = self.b.ty_u32();
        let var = match self.subgroup_id_var {
            Some(v) => v,
            None => {
                self.b.add_capability(CAP_GROUP_NON_UNIFORM);
                let v = self.builtin_input(u32_ty, BUILTIN_SUBGROUP_ID);
                self.subgroup_id_var = Some(v);
                v
            }
        };
        self.b.load(u32_ty, var)
    }

    fn num_workgroups(&mut self) -> u32 {
        let uvec3_ty = self.b.ty_uvec3();
        let var = match self.num_workgroups_var {
            Some(v) => v,
            None => {
                let v = self.builtin_input(uvec3_ty, BUILTIN_NUM_WORKGROUPS);
                self.num_workgroups_var = Some(v);
                v
            }
        };
        self.b.load(uvec3_ty, var)
    }

    fn mesh_lane(&mut self, max: u32) -> u32 {
        let lane = self.load_local_invocation_index();
        if self.ngg() {
            return lane;
        }
        let u32_ty = self.b.ty_u32();
        let last = self.b.const_u32(max.clamp(1, 256) - 1);
        self.b.glsl(u32_ty, GLSL_U_MIN, &[lane, last])
    }

    fn stage_distances(&self) -> Result<Option<(u32, u32)>, SpirvError> {
        if self.opts.vs_pos_format == 0 {
            return Ok(None);
        }
        crate::native::clip_distances(self.opts.vs_pos_format, self.opts.vs_clip_cntl)
            .map(Some)
            .map_err(|e| SpirvError::Lowering(e.to_string()))
    }

    fn mesh_distances(&self) -> (u32, u32) {
        if !self.ngg() {
            return (0, 0);
        }
        self.stage_distances().ok().flatten().unwrap_or((0, 0))
    }

    fn vs_distance_var(&mut self, cull: bool, len: u32) -> u32 {
        let slot = if cull { self.vs_cull_out } else { self.vs_clip_out };
        if let Some(v) = slot {
            return v;
        }
        let (cap, builtin) = if cull {
            (CAP_CULL_DISTANCE, BUILTIN_CULL_DISTANCE)
        } else {
            (CAP_CLIP_DISTANCE, BUILTIN_CLIP_DISTANCE)
        };
        self.b.add_capability(cap);
        let f32_ty = self.b.ty_f32();
        let arr_ty = self.b.ty_array(f32_ty, len);
        let ptr_ty = self.b.ty_ptr(SC_OUTPUT, arr_ty);
        let v = self.b.global_var(ptr_ty, SC_OUTPUT);
        self.b.decorate(v, DEC_BUILTIN, &[builtin]);
        self.b.add_interface_var(v);
        if cull {
            self.vs_cull_out = Some(v);
        } else {
            self.vs_clip_out = Some(v);
        }
        v
    }

    fn mesh_vertex_block(&mut self) -> u32 {
        if let Some(v) = self.mesh_pos_out {
            return v;
        }
        let max_v = self.opts.mesh_max_vertices.clamp(1, 256);
        let f32_ty = self.b.ty_f32();
        let vec4_ty = self.b.ty_vec4_f32();
        let (clip, cull) = self.mesh_distances();
        let mut members = vec![vec4_ty];
        if clip > 0 {
            self.b.add_capability(CAP_CLIP_DISTANCE);
            members.push(self.b.ty_array(f32_ty, clip));
        }
        if cull > 0 {
            self.b.add_capability(CAP_CULL_DISTANCE);
            members.push(self.b.ty_array(f32_ty, cull));
        }
        let blk_ty = self.b.ty_struct(members, StructKind::MeshVertexBlock);
        self.b.decorate(blk_ty, DEC_BLOCK, &[]);
        self.b.member_decorate(blk_ty, 0, DEC_BUILTIN, &[BUILTIN_POSITION]);
        if clip > 0 {
            self.b.member_decorate(blk_ty, 1, DEC_BUILTIN, &[BUILTIN_CLIP_DISTANCE]);
        }
        if cull > 0 {
            let at = if clip > 0 { 2 } else { 1 };
            self.b.member_decorate(blk_ty, at, DEC_BUILTIN, &[BUILTIN_CULL_DISTANCE]);
        }
        let arr_ty = self.b.ty_array(blk_ty, max_v);
        let ptr_ty = self.b.ty_ptr(SC_OUTPUT, arr_ty);
        let v = self.b.global_var(ptr_ty, SC_OUTPUT);
        self.b.add_interface_var(v);
        self.mesh_pos_out = Some(v);
        v
    }

    fn mesh_prim_vars(&mut self) -> (u32, u32) {
        let max_p = self.opts.mesh_max_primitives.clamp(1, 256);
        let u32_ty = self.b.ty_u32();
        let indices = match self.mesh_prim_indices_out {
            Some(v) => v,
            None => {
                let (elem, builtin) = match self.opts.mesh_topology {
                    MeshTopology::Triangles => (self.b.ty_uvec3(), BUILTIN_PRIMITIVE_TRIANGLE_INDICES_EXT),
                    MeshTopology::Lines => (self.b.ty_uvec2(), BUILTIN_PRIMITIVE_LINE_INDICES_EXT),
                    MeshTopology::Points => (u32_ty, BUILTIN_PRIMITIVE_POINT_INDICES_EXT),
                };
                let arr_ty = self.b.ty_array(elem, max_p);
                let ptr_ty = self.b.ty_ptr(SC_OUTPUT, arr_ty);
                let v = self.b.global_var(ptr_ty, SC_OUTPUT);
                self.b.decorate(v, DEC_BUILTIN, &[builtin]);
                self.b.add_interface_var(v);
                self.mesh_prim_indices_out = Some(v);
                v
            }
        };
        let cull = match self.mesh_cull_prim_out {
            Some(v) => v,
            None => {
                let bool_ty = self.b.ty_bool();
                let arr_ty = self.b.ty_array(bool_ty, max_p);
                let ptr_ty = self.b.ty_ptr(SC_OUTPUT, arr_ty);
                let v = self.b.global_var(ptr_ty, SC_OUTPUT);
                self.b.decorate(v, DEC_BUILTIN, &[BUILTIN_CULL_PRIMITIVE_EXT]);
                self.b.decorate(v, DEC_PER_PRIMITIVE_EXT, &[]);
                self.b.add_interface_var(v);
                self.mesh_cull_prim_out = Some(v);
                v
            }
        };
        (indices, cull)
    }

    fn mesh_prim_index_type(&mut self) -> u32 {
        match self.opts.mesh_topology {
            MeshTopology::Triangles => self.b.ty_uvec3(),
            MeshTopology::Lines => self.b.ty_uvec2(),
            MeshTopology::Points => self.b.ty_u32(),
        }
    }

    fn set_ngg_counts(&mut self, exports: &[super::task::ExportGuard<'_>; 2]) -> [u32; 2] {
        let all = self.b.const_u32(u32::MAX);
        self.write_sgpr(126, all);
        self.write_sgpr(127, all);
        let values = exports.each_ref().map(|guard| self.read_op_u32(&guard.count));
        let counts = if self.opts.target.gfx == super::HostGfx::Gfx11 {
            values
        } else {
            let ty = self.b.ty_u32();
            let scope = self.b.const_u32(SCOPE_SUBGROUP);
            self.b.add_capability(CAP_GROUP_NON_UNIFORM_SHUFFLE);
            let x = match &self.mesh_grid {
                Some(grid) => grid.group,
                None => {
                    let group = self.load_workgroup_id();
                    self.b.composite_extract(ty, group, 0)
                }
            };
            let mask = self.b.const_u32(31);
            let src = self.b.emit_res(OP_BITWISE_AND, ty, &[x, mask]);
            values.map(|v| self.b.emit_res(OP_GROUP_NON_UNIFORM_SHUFFLE, ty, &[scope, v, src]))
        };
        let counts = if let Some(grid) = self.mesh_grid.take() {
            let last = self.b.current_label();
            let ty = self.b.ty_u32();
            let zero = self.b.const_u32(0);
            self.b.branch(grid.join);
            self.b.label(grid.join);
            self.invalidate_cache();
            counts.map(|v| self.b.phi(ty, &[(zero, grid.start), (v, last)]))
        } else {
            counts
        };
        self.b.emit(OP_SET_MESH_OUTPUTS_EXT, &counts);
        self.mesh_outputs_set = true;
        counts
    }

    fn emit_ngg_triangle(&mut self, vertices: u32, lane: u32, inputs: [Operand; 3]) {
        let ty = self.b.ty_u32();
        let one = self.b.const_u32(1);
        let last = self.b.emit_res(OP_I_SUB, ty, &[vertices, one]);
        let triangle = inputs.map(|input| {
            let index = self.read_op_u32(&input);
            self.b.glsl(ty, GLSL_U_MIN, &[last, index])
        });
        let (indices, cull) = self.mesh_prim_vars();
        let elem = self.mesh_prim_index_type();
        let value = self.b.composite_construct(elem, &triangle);
        let elem_ptr = self.b.ty_ptr(SC_OUTPUT, elem);
        let at = self.b.access_chain(elem_ptr, indices, &[lane]);
        self.b.store(at, value);
        let no = self.b.const_bool(false);
        let bool_ty = self.b.ty_bool();
        let bool_ptr = self.b.ty_ptr(SC_OUTPUT, bool_ty);
        let flag = self.b.access_chain(bool_ptr, cull, &[lane]);
        self.b.store(flag, no);
    }

    fn share_ngg_counts(&mut self, regs: [u8; 2]) {
        let ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let wave = self.subgroup_id();
        let sender = self.b.emit_res(OP_I_EQUAL, bool_ty, &[wave, zero]);
        let lane = self.subgroup_local_id();
        let leader = self.b.emit_res(OP_I_EQUAL, bool_ty, &[lane, zero]);
        let write = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[sender, leader]);
        let lds = self.lds_var();
        let ptr = self.b.ty_ptr(SC_WORKGROUP, ty);
        let slots = [1, 0].map(|i| {
            let index = self.b.const_u32(i);
            self.b.access_chain(ptr, lds, &[index])
        });
        let values = regs.map(|r| self.read_sgpr(r));
        let publish = self.b.alloc_id();
        let join = self.b.alloc_id();
        self.b.selection_merge(join);
        self.b.branch_cond(write, publish, join);
        self.b.label(publish);
        for i in 0..2 {
            self.b.store(slots[i], values[i]);
        }
        self.b.branch(join);
        self.b.label(join);
        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sem = self.b.const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
        self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem]);
        for i in 0..2 {
            let shared = self.b.load(ty, slots[i]);
            let count = self.b.select(ty, sender, values[i], shared);
            self.write_sgpr(regs[i], count);
        }
        let all = self.b.const_u32(u32::MAX);
        self.write_sgpr(126, all);
        self.write_sgpr(127, all);
    }

    fn lower_ngg_mesh(
        &mut self,
        mut rest: &[Region],
        plan: super::task::MeshPlan<'_>,
    ) -> Result<bool, SpirvError> {
        if let Some(group) = plan.group {
            self.lower_block_body(&self.cfg.blocks[0])?;
            for inst in group {
                self.lower_inst(inst)?;
            }
            rest = &rest[1..];
        }
        rest = &rest[..rest.len() - 3 - usize::from(plan.counts.is_some())];
        if matches!(plan.counts, Some(Counts::Exact(_))) && self.scalar_cache_only && !self.coherent {
            self.task.meshlet = self.meshlet_header(rest);
            self.task.triangle = self.triangle_load(rest);
        }
        for item in rest {
            if self.lower_region(item)? {
                return Ok(true);
            }
        }
        self.task.meshlet = None;
        self.task.triangle = None;

        let bool_ty = self.b.ty_bool();
        let counts = match plan.counts {
            Some(Counts::Exact(_)) => Some(self.set_ngg_counts(&plan.exports)),
            Some(Counts::Shared(regs)) => {
                self.share_ngg_counts(regs);
                None
            }
            None => None,
        };
        for (i, guard) in plan.exports.iter().enumerate() {
            let (count, lane) = match counts {
                Some(pair) => (pair[i], self.load_local_invocation_index()),
                None => (self.read_op_u32(&guard.count), self.read_op_u32(&guard.lane)),
            };
            let mut emit = self.b.emit_res(OP_S_GREATER_THAN, bool_ty, &[count, lane]);
            if i == 0 && counts.is_none() {
                let exec = self.exec_active();
                emit = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[exec, emit]);
            }
            let body = self.b.alloc_id();
            let merge = self.b.alloc_id();
            self.b.selection_merge_lanes(merge);
            self.b.branch_cond(emit, body, merge);
            self.b.label(body);
            self.exec_all = true;
            if let (1, Some([vertices, _]), Some(Counts::Exact(indices))) = (i, counts, plan.counts) {
                self.emit_ngg_triangle(vertices, lane, indices);
            } else {
                for inst in guard.body {
                    self.lower_inst(inst)?;
                }
            }
            self.exec_all = false;
            self.b.branch(merge);
            self.b.label(merge);
            self.invalidate_cache();
        }
        Ok(false)
    }

    fn init_ngg_mesh(&mut self) {
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        if self.cfg.live_in_sgprs[3] {
            let wave = self.subgroup_id();
            let c24 = self.b.const_u32(24);
            let info = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[wave, c24]);
            self.write_sgpr(3, info);
        }
        if self.cfg.read_vgprs[5] {
            let group = match &self.mesh_grid {
                Some(grid) => grid.group,
                None => self.linear_group(),
            };
            let step = self.b.const_u32(self.opts.ngg_es_verts);
            let vertex = self.b.emit_res(OP_I_MUL, u32_ty, &[group, step]);
            self.write_vgpr_raw(5, vertex);
        }
        if self.mesh_fallback.is_some() {
            self.mesh_outputs_set = true;
            self.mesh_fallback_init_prims();
            return;
        }
        let max_v = self.b.const_u32(self.opts.mesh_max_vertices.clamp(1, 256));
        let prims = self.opts.mesh_max_primitives.clamp(1, 256);
        let max_p = self.b.const_u32(prims);
        self.b.emit(OP_SET_MESH_OUTPUTS_EXT, &[max_v, max_p]);
        self.mesh_outputs_set = true;
        self.mesh_vertex_block();
        let (indices, cull) = self.mesh_prim_vars();
        let lane = self.load_local_invocation_index();
        let elem = self.mesh_prim_index_type();
        let zero = self.b.const_null(elem);
        let elem_ptr = self.b.ty_ptr(SC_OUTPUT, elem);
        let yes = self.b.const_bool(true);
        let bool_ptr = self.b.ty_ptr(SC_OUTPUT, bool_ty);
        let lanes = if self.harness.is_some() {
            if self.wave64 { 64 } else { 32 }
        } else {
            self.opts.workgroup_size.iter().map(|&n| n.max(1)).product::<u32>()
        };
        let last = self.b.const_u32(prims - 1);
        let mut base = 0;
        while base < prims {
            let slot = if base == 0 {
                lane
            } else {
                let off = self.b.const_u32(base);
                self.b.emit_res(OP_I_ADD, u32_ty, &[lane, off])
            };
            let at = if base + lanes <= prims {
                slot
            } else {
                let inside = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[slot, max_p]);
                self.b.select(u32_ty, inside, slot, last)
            };
            let index = self.b.access_chain(elem_ptr, indices, &[at]);
            self.b.store(index, zero);
            let culled = self.b.access_chain(bool_ptr, cull, &[at]);
            self.b.store(culled, yes);
            base += lanes;
        }
    }

    /// True when the merged program running ([`super::VARIANT`]) is one of `mask`. A word past
    /// the last program is none of them, so a merged object dispatched with a wrong word runs
    /// only the shared instructions instead of shifting past 31.
    fn variant_in(&mut self, mask: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let pc_var = self.b.push_constants_var();
        let ptr_ty = self.b.ty_ptr(SC_PUSH_CONSTANT, u32_ty);
        let c0 = self.b.const_u32(0);
        let word = self.b.const_u32(super::VARIANT);
        let at = self.b.access_chain(ptr_ty, pc_var, &[c0, word]);
        let variant = self.b.load(u32_ty, at);
        let programs = self.b.const_u32(crate::merge::MAX_PROGRAMS as u32);
        let known = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[variant, programs]);
        let mask = self.b.const_u32(mask);
        let by = self.b.emit_res(OP_SELECT, u32_ty, &[known, variant, c0]);
        let shifted = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[mask, by]);
        let one = self.b.const_u32(1);
        let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[shifted, one]);
        let set = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[bit, c0]);
        self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[known, set])
    }

    pub(crate) fn eval_branch_cond(&mut self, cond_op: &str) -> u32 {
        self.eval_branch_cond_in_block(cond_op, None)
    }

    pub(crate) fn eval_branch_cond_in_block(&mut self, cond_op: &str, header: Option<usize>) -> u32 {
        let bool_ty = self.b.ty_bool();
        let local_vcc = self.w64_local_half
            && self.w64.active()
            && header.is_some_and(|b| self.w64_local_vcc_branches.contains(&b));
        match cond_op {
            "s_cbranch_scc0" => {
                let scc = self.read_scc();
                self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[scc])
            }
            "s_cbranch_scc1" => self.read_scc(),
            "s_cbranch_vccz" => {
                if local_vcc {
                    self.is_reg_mask_zero_local(106)
                } else {
                    self.is_reg_mask_zero(106)
                }
            }
            "s_cbranch_vccnz" => {
                let z = if local_vcc {
                    self.is_reg_mask_zero_local(106)
                } else {
                    self.is_reg_mask_zero(106)
                };
                self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[z])
            }
            "s_cbranch_execz" => self.is_reg_mask_zero(126),
            "s_cbranch_execnz" => {
                let z = self.is_reg_mask_zero(126);
                self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[z])
            }
            c if let Some(mask) = super::cfg::variant_of(c) => self.variant_in(mask),
            _ => self.b.const_bool(false),
        }
    }

    fn block_is_empty(&self, blk_id: usize) -> bool {
        if self.harness.is_some()
            || self.opts.probe.is_some()
            || self.rq.by_header.contains_key(&blk_id)
            || self.rq.merged_by_block.contains_key(&blk_id)
        {
            return false;
        }
        self.cfg.blocks[blk_id].insts.is_empty()
    }

    pub(crate) fn region_is_empty(&self, region: &Region) -> bool {
        match region {
            Region::Block(b) => self.block_is_empty(*b),
            Region::Seq(items) => items.iter().all(|r| self.region_is_empty(r)),
            _ => false,
        }
    }

    fn sm_region_is_empty(&self, region: &SmRegion) -> bool {
        let SmRegion::Chain { blocks, tail } = region;
        matches!(tail, SmTail::MergeBreak) && blocks.iter().all(|&b| self.block_is_empty(b))
    }

    pub(crate) fn lower_region(&mut self, region: &Region) -> Result<bool, SpirvError> {
        if let Region::If {
            header,
            cond_op: "s_cbranch_execz",
            then_body,
            else_body: Some(body),
        } = region
            && matches!(&**then_body, Region::Seq(items) if items.is_empty())
            && let Some(plan) = self.guarded_format(*header, body)
        {
            self.guarded_formats.push(plan);
            let result = self.lower_region_body(region);
            self.guarded_formats.pop();
            return result;
        }
        self.lower_region_body(region)
    }

    fn lower_region_body(&mut self, region: &Region) -> Result<bool, SpirvError> {
        match region {
            Region::Block(b) => {
                self.lower_block_body(&self.cfg.blocks[*b])?;
                Ok(false)
            }
            Region::End(b) => {
                self.lower_block_body(&self.cfg.blocks[*b])?;
                self.emit_epilogue_return();
                Ok(true)
            }
            Region::Seq(items) => {
                let enabled = self.opts.stage == ShaderStage::Mesh
                    && self.wave64
                    && self.cfg.modifies_exec
                    && self.opts.target.gfx == super::HostGfx::Gfx12
                    && self.opts.target.native_lanes()
                    && self.harness.is_none()
                    && self.opts.probe.is_none()
                    && !self.w64.active()
                    && !self.rq.is_active()
                    && !self.nvidia_shapes
                    && self.opts.card_check.is_none()
                    && self.opts.card_range.is_none()
                    && !self.opts.full_buffers
                    && self.scalar_cache_only
                    && !self.coherent
                    && !self.cfg.uses_dynamic_vgprs;
                let mut rest = items.as_slice();
                while let Some((first, tail)) = rest.split_first() {
                    if enabled
                        && rest.len() > 1
                        && let Some((n, group)) = self.coupled_branches(rest)
                    {
                        self.lower_region(&group)?;
                        rest = &rest[n..];
                    } else {
                        if self.lower_region(first)? {
                            return Ok(true);
                        }
                        rest = tail;
                    }
                }
                Ok(false)
            }
            Region::Loop(body) => self.lower_loop_with(body, |ctx| ctx.lower_region(body)),
            Region::Break => {
                let top = self
                    .loops
                    .last_mut()
                    .ok_or_else(|| SpirvError::Lowering("break outside a loop".into()))?;
                top.2 = true;
                let merge = top.0;
                self.b.branch(merge);
                Ok(true)
            }
            Region::Continue => {
                let cont = self
                    .loops
                    .last()
                    .ok_or_else(|| SpirvError::Lowering("continue outside a loop".into()))?
                    .1;
                self.b.branch(cont);
                Ok(true)
            }
            Region::Return => {
                self.emit_epilogue_return();
                Ok(true)
            }
            Region::Exit(i) => {
                let var = self.exit_var();
                let v = self.b.const_u32(*i);
                self.b.store(var, v);
                let top = self
                    .loops
                    .last_mut()
                    .ok_or_else(|| SpirvError::Lowering("loop exit outside a loop".into()))?;
                top.2 = true;
                let merge = top.0;
                self.b.branch(merge);
                Ok(true)
            }
            Region::Dispatch(arms) => {
                let _tally = super::op_tally::structure(super::op_tally::OUTSIDE, "dispatch");
                let var = self.exit_var();
                let u32_ty = self.b.ty_u32();
                let sel = self.b.load(u32_ty, var);
                self.lower_dispatch(sel, arms, 0)
            }
            Region::If {
                header,
                cond_op,
                then_body,
                else_body,
            } => {
                self.lower_block_body(&self.cfg.blocks[*header])?;
                let then_empty = self.region_is_empty(then_body);
                let else_empty = else_body
                    .as_deref()
                    .is_none_or(|er| self.region_is_empty(er));
                if then_empty && else_empty {
                    return Ok(false);
                }
                if let Some(mut source) = self.task.triangle
                    && source.header == *header
                    && source.value.is_none()
                {
                    source.value = Some(self.read_triangle_word(source));
                    self.task.triangle = Some(source);
                }
                if matches!(self.opts.stage, ShaderStage::Mesh | ShaderStage::Compute)
                    && self.opts.target.gfx == super::HostGfx::Gfx12
                    && self.opts.target.native_lanes()
                    && self.harness.is_none() && self.opts.probe.is_none()
                    && !self.w64.active() && !self.rq.is_active() && !self.nvidia_shapes
                    && self.opts.card_check.is_none() && self.opts.card_range.is_none()
                    && !self.opts.full_buffers && self.scalar_cache_only
                    && self.selected_addend.is_none()
                    && matches!(*cond_op, "s_cbranch_scc0" | "s_cbranch_scc1")
                    && let Some(other) = else_body.as_deref()
                    && let Some((site, a, b)) = self.load_addends(then_body, other)
                {
                    let cond = self.eval_branch_cond(cond_op);
                    let ty = self.b.ty_u32();
                    let a = self.b.const_u32(a);
                    let b = self.b.const_u32(b);
                    self.selected_addend = Some((site, self.b.select(ty, cond, a, b)));
                    let result = self.lower_region(then_body);
                    self.selected_addend = None;
                    return result;
                }
                let lane_arm = match (*cond_op, then_body.as_ref(), else_body.as_deref()) {
                    ("s_cbranch_execz", Region::Seq(skip), Some(Region::Block(b))) if skip.is_empty() => Some(*b),
                    ("s_cbranch_execnz", Region::Block(b), None) => Some(*b),
                    _ => None,
                };
                if let Some(b) = lane_arm
                    && self.opts.target.native_lanes()
                    && self.opts.stage == ShaderStage::Compute
                    && self.can_clobber_dead_vgprs()
                    && !self.w64.active()
                    && !self.rq.is_active()
                    && self.exec_in.get(b).is_some_and(|s| s.exec != super::execflow::ALL)
                    && super::execflow::empty_on_zero(&self.cfg.blocks[b].insts, self.wave64, self.quads)
                {
                    if self.exec_in[b].exec_at_most_one()
                        && !self.cache.contains_key(&RegKey::ExecLane)
                        && self.cfg.blocks[b].insts.iter().any(|i| i.name().is_some_and(|n| n.starts_with("buffer_atomic_")))
                    {
                        self.cache_single_exec_lane();
                    }
                    self.lower_block_body(&self.cfg.blocks[b])?;
                    return Ok(false);
                }
                let _tally = super::op_tally::structure(cond_op, "if");
                let cond = self.eval_branch_cond(cond_op);
                self.lower_if_arms(
                    cond,
                    then_empty,
                    else_empty,
                    |ctx| ctx.lower_region(then_body),
                    |ctx| ctx.lower_region(else_body.as_deref().expect("checked non-empty")),
                )
            }
        }
    }

    pub(crate) fn lower_loop_with(
        &mut self,
        body: &Region,
        lower_body: impl FnOnce(&mut Self) -> Result<bool, SpirvError>,
    ) -> Result<bool, SpirvError> {
        let _tally = super::op_tally::structure(super::op_tally::OUTSIDE, "loop");
        let wf_guard_merge = if self.w64_local_half
            && self.w64.active()
            && super::wave64::extract_single_block_loop(body)
                .is_some_and(|(b, _, _)| self.w64_guarded_waterfalls.contains(&b))
        {
            let my_exec_z = self.is_reg_mask_zero(126);
            let wf_body = self.b.alloc_id();
            let wf_merge = self.b.alloc_id();
            self.b.selection_merge(wf_merge);
            self.b.branch_cond(my_exec_z, wf_merge, wf_body);
            self.b.label(wf_body);
            self.invalidate_cache();
            Some(wf_merge)
        } else {
            None
        };
        let outer_format = self.loop_format;
        self.loop_format = self.invariant_format(body);
        let outer = self.loop_images;
        self.loop_images = self.invariant_images(body);
        let header = self.b.alloc_id();
        let entry = self.b.alloc_id();
        let cont = self.b.alloc_id();
        let merge = self.b.alloc_id();
        self.b.branch(header);
        self.b.label(header);
        self.invalidate_cache();
        if self.harness.is_some() {
            let ok = self.harness_tick();
            self.b.loop_merge(merge, cont);
            self.b.branch_cond(ok, entry, merge);
        } else {
            self.b.loop_merge(merge, cont);
            self.b.branch(entry);
        }
        self.b.label(entry);
        self.loops.push((merge, cont, false));
        self.clobber_dead_loop_vgprs(body);
        let body_res = lower_body(self);
        self.loop_images = outer;
        self.loop_format = outer_format;
        let ended = body_res?;
        if !ended {
            self.b.branch(cont);
        }
        let (_, _, broke) = self.loops.pop().unwrap_or((merge, cont, true));
        self.b.label(cont);
        self.invalidate_cache();
        self.b.branch(header);
        self.b.label(merge);
        self.invalidate_cache();
        if let Some(wf_merge) = wf_guard_merge {
            self.b.branch(wf_merge);
            self.b.label(wf_merge);
            self.invalidate_cache();
        }
        if broke {
            Ok(false)
        } else if self.harness.is_some() {
            self.emit_epilogue_return();
            Ok(true)
        } else {
            self.b.unreachable();
            Ok(true)
        }
    }

    fn lower_dom_arm(
        &mut self,
        lbl: u32,
        merge_lbl: u32,
        saved: Option<&HashMap<RegKey, u32>>,
        lower_arm: impl FnOnce(&mut Self) -> Result<bool, SpirvError>,
    ) -> Result<(bool, Option<WrittenRegs>), SpirvError> {
        self.b.label(lbl);
        if let Some(s) = saved {
            self.cache = s.clone();
            self.sbuffer_vsharp_cache.clear();
            self.flushed_f32.clear();
            self.push_written_track();
        } else {
            self.invalidate_cache();
        }
        let res = lower_arm(self);
        let written = saved.is_some().then(|| self.pop_written_track());
        let ended = res?;
        if !ended {
            self.b.branch(merge_lbl);
        }
        Ok((ended, written))
    }

    pub(crate) fn lower_if_arms(
        &mut self,
        cond: u32,
        then_empty: bool,
        else_empty: bool,
        lower_then: impl FnOnce(&mut Self) -> Result<bool, SpirvError>,
        lower_else: impl FnOnce(&mut Self) -> Result<bool, SpirvError>,
    ) -> Result<bool, SpirvError> {
        let dom = self.can_propagate_dom_cache();
        let saved = dom.then(|| self.cache.clone());
        let merge_lbl = self.b.alloc_id();
        if then_empty {
            let else_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(cond, merge_lbl, else_lbl);
            let (_, else_written) =
                self.lower_dom_arm(else_lbl, merge_lbl, saved.as_ref(), lower_else)?;
            self.b.label(merge_lbl);
            if let Some(s) = saved {
                self.restore_dom_cache(s, &else_written.unwrap_or_default());
            } else {
                self.invalidate_cache();
            }
            return Ok(false);
        }
        let then_lbl = self.b.alloc_id();
        if !else_empty {
            let else_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(cond, then_lbl, else_lbl);
            let (then_ended, then_written) =
                self.lower_dom_arm(then_lbl, merge_lbl, saved.as_ref(), lower_then)?;
            let (else_ended, else_written) =
                self.lower_dom_arm(else_lbl, merge_lbl, saved.as_ref(), lower_else)?;
            self.b.label(merge_lbl);
            if then_ended && else_ended {
                self.b.unreachable();
                self.invalidate_cache();
                return Ok(true);
            }
            if let Some(s) = saved {
                let mut w = then_written.unwrap_or_default();
                if let Some(ew) = else_written {
                    w.union_with(&ew);
                }
                self.restore_dom_cache(s, &w);
            } else {
                self.invalidate_cache();
            }
            Ok(false)
        } else {
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(cond, then_lbl, merge_lbl);
            let (_, then_written) =
                self.lower_dom_arm(then_lbl, merge_lbl, saved.as_ref(), lower_then)?;
            self.b.label(merge_lbl);
            if let Some(s) = saved {
                self.restore_dom_cache(s, &then_written.unwrap_or_default());
            } else {
                self.invalidate_cache();
            }
            Ok(false)
        }
    }

    pub(crate) fn exit_var(&mut self) -> u32 {
        if let Some(v) = self.exit_var {
            return v;
        }
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        let v = self.b.local_var_init(u32_ty, zero);
        self.exit_var = Some(v);
        v
    }

    fn lower_dispatch(&mut self, sel: u32, arms: &[Region], at: u32) -> Result<bool, SpirvError> {
        let Some((arm, rest)) = arms.split_first() else {
            return Ok(false);
        };
        if rest.is_empty() {
            return self.lower_region(arm);
        }
        let bool_ty = self.b.ty_bool();
        let k = self.b.const_u32(at);
        let cond = self.b.emit_res(OP_I_EQUAL, bool_ty, &[sel, k]);
        let merge = self.b.alloc_id();
        let then_lbl = self.b.alloc_id();
        let else_lbl = self.b.alloc_id();
        self.b.selection_merge(merge);
        self.b.branch_cond(cond, then_lbl, else_lbl);
        self.b.label(then_lbl);
        self.invalidate_cache();
        let then_ended = self.lower_region(arm)?;
        if !then_ended {
            self.b.branch(merge);
        }
        self.b.label(else_lbl);
        self.invalidate_cache();
        let else_ended = self.lower_dispatch(sel, rest, at + 1)?;
        if !else_ended {
            self.b.branch(merge);
        }
        self.b.label(merge);
        self.invalidate_cache();
        if then_ended && else_ended {
            self.b.unreachable();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn emit_sm_region(
        &mut self,
        region: &SmRegion,
        pc_var: u32,
        case_exit_lbl: u32,
        merge_break_lbl: Option<u32>,
    ) -> Result<(), SpirvError> {
        let end_pc = self.b.const_u32(u32::MAX);
        let u32_ty = self.b.ty_u32();
        let SmRegion::Chain { blocks, tail } = region;
        for &b in blocks {
            self.lower_block_body(&self.cfg.blocks[b])?;
        }
        match tail {
            SmTail::DispatchJump(next_pc) => {
                let pc_c = self.b.const_u32(*next_pc);
                self.b.store(pc_var, pc_c);
                self.b.branch(case_exit_lbl);
            }
            SmTail::DispatchBranch {
                cond_op,
                taken,
                not_taken,
            } => {
                let cond = self.eval_branch_cond(cond_op);
                let tc = self.b.const_u32(*taken);
                let fc = self.b.const_u32(*not_taken);
                let next = self.b.select(u32_ty, cond, tc, fc);
                self.b.store(pc_var, next);
                self.b.branch(case_exit_lbl);
            }
            SmTail::DispatchCall {
                dst_sgpr,
                target,
                ret_pc,
            } => {
                let ret_c = self.b.const_u32(*ret_pc);
                let z = self.b.const_u32(0);
                self.write_sgpr(*dst_sgpr, ret_c);
                self.write_sgpr(dst_sgpr.saturating_add(1), z);
                let tc = self.b.const_u32(*target);
                self.b.store(pc_var, tc);
                self.b.branch(case_exit_lbl);
            }
            SmTail::DispatchIndirect { src_sgpr } => {
                let target_pc = self.read_sgpr(*src_sgpr);
                self.b.store(pc_var, target_pc);
                self.b.branch(case_exit_lbl);
            }
            SmTail::MergeBreak => {
                self.b.branch(merge_break_lbl.unwrap_or_else(|| {
                    let _ = end_pc;
                    case_exit_lbl
                }));
            }
            SmTail::InlineIf {
                cond_op,
                invert_cond,
                then_region,
                else_region,
                cont,
            } => {
                let then_empty = self.sm_region_is_empty(then_region);
                let else_empty = else_region
                    .as_deref()
                    .is_none_or(|er| self.sm_region_is_empty(er));
                if then_empty && else_empty {
                    self.emit_sm_region(cont, pc_var, case_exit_lbl, merge_break_lbl)?;
                    return Ok(());
                }
                let mut cond = self.eval_branch_cond(cond_op);
                if *invert_cond {
                    let bool_ty = self.b.ty_bool();
                    cond = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[cond]);
                }
                let dom = self.can_propagate_dom_cache();
                let saved = dom.then(|| self.cache.clone());
                let if_merge_lbl = self.b.alloc_id();
                if then_empty {
                    let else_r = else_region.as_deref().expect("checked non-empty");
                    let else_lbl = self.b.alloc_id();
                    self.b.selection_merge(if_merge_lbl);
                    self.b.branch_cond(cond, if_merge_lbl, else_lbl);

                    self.b.label(else_lbl);
                    if let Some(ref s) = saved {
                        self.cache = s.clone();
                        self.sbuffer_vsharp_cache.clear();
                        self.flushed_f32.clear();
                        self.push_written_track();
                    } else {
                        self.invalidate_cache();
                    }
                    let else_res =
                        self.emit_sm_region(else_r, pc_var, case_exit_lbl, Some(if_merge_lbl));
                    let else_written = saved.is_some().then(|| self.pop_written_track());
                    else_res?;

                    self.b.label(if_merge_lbl);
                    if let Some(s) = saved {
                        self.restore_dom_cache(s, &else_written.unwrap_or_default());
                    } else {
                        self.invalidate_cache();
                    }
                } else if let Some(else_r) = else_region
                    && !else_empty
                {
                    let then_lbl = self.b.alloc_id();
                    let else_lbl = self.b.alloc_id();
                    self.b.selection_merge(if_merge_lbl);
                    self.b.branch_cond(cond, then_lbl, else_lbl);

                    self.b.label(then_lbl);
                    if let Some(ref s) = saved {
                        self.cache = s.clone();
                        self.sbuffer_vsharp_cache.clear();
                        self.flushed_f32.clear();
                        self.push_written_track();
                    } else {
                        self.invalidate_cache();
                    }
                    let then_res =
                        self.emit_sm_region(then_region, pc_var, case_exit_lbl, Some(if_merge_lbl));
                    let then_written = saved.is_some().then(|| self.pop_written_track());
                    then_res?;

                    self.b.label(else_lbl);
                    if let Some(ref s) = saved {
                        self.cache = s.clone();
                        self.sbuffer_vsharp_cache.clear();
                        self.flushed_f32.clear();
                        self.push_written_track();
                    } else {
                        self.invalidate_cache();
                    }
                    let else_res =
                        self.emit_sm_region(else_r, pc_var, case_exit_lbl, Some(if_merge_lbl));
                    let else_written = saved.is_some().then(|| self.pop_written_track());
                    else_res?;

                    self.b.label(if_merge_lbl);
                    if let Some(s) = saved {
                        let mut w = then_written.unwrap_or_default();
                        if let Some(ew) = else_written {
                            w.union_with(&ew);
                        }
                        self.restore_dom_cache(s, &w);
                    } else {
                        self.invalidate_cache();
                    }
                } else {
                    let then_lbl = self.b.alloc_id();
                    self.b.selection_merge(if_merge_lbl);
                    self.b.branch_cond(cond, then_lbl, if_merge_lbl);

                    self.b.label(then_lbl);
                    if let Some(ref s) = saved {
                        self.cache = s.clone();
                        self.sbuffer_vsharp_cache.clear();
                        self.flushed_f32.clear();
                        self.push_written_track();
                    } else {
                        self.invalidate_cache();
                    }
                    let then_res =
                        self.emit_sm_region(then_region, pc_var, case_exit_lbl, Some(if_merge_lbl));
                    let then_written = saved.is_some().then(|| self.pop_written_track());
                    then_res?;

                    self.b.label(if_merge_lbl);
                    if let Some(s) = saved {
                        self.restore_dom_cache(s, &then_written.unwrap_or_default());
                    } else {
                        self.invalidate_cache();
                    }
                }
                self.emit_sm_region(cont, pc_var, case_exit_lbl, merge_break_lbl)?;
            }
        }
        Ok(())
    }

    fn lower_state_machine(&mut self) -> Result<(), SpirvError> {
        let _tally = super::op_tally::structure(super::op_tally::OUTSIDE, "state machine");
        let plan = self.cfg.plan_state_machine();
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let c0 = self.b.const_u32(0);
        let pc_var = self.b.local_var_init(u32_ty, c0);
        self.pc_var = Some(pc_var);

        let n_blocks = self.cfg.blocks.len() as u32;
        let n_blocks_c = self.b.const_u32(n_blocks);
        let end_pc = self.b.const_u32(u32::MAX);

        let loop_hdr = self.b.alloc_id();
        let loop_body = self.b.alloc_id();
        let loop_cont = self.b.alloc_id();
        let loop_merge = self.b.alloc_id();

        self.b.branch(loop_hdr);

        self.b.label(loop_hdr);
        self.invalidate_cache();
        let cur_pc = self.b.load(u32_ty, pc_var);
        let keep = self
            .b
            .emit_res(OP_U_LESS_THAN, bool_ty, &[cur_pc, n_blocks_c]);
        let keep = if self.harness.is_some() {
            let ok = self.harness_tick();
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[keep, ok])
        } else {
            keep
        };
        self.b.loop_merge(loop_merge, loop_cont);
        self.b.branch_cond(keep, loop_body, loop_merge);

        self.b.label(loop_body);
        if plan.entries.len() <= 64 {
            let switch_merge = self.b.alloc_id();
            let default_lbl = self.b.alloc_id();
            let case_labels: Vec<u32> = (0..plan.entries.len()).map(|_| self.b.alloc_id()).collect();
            let cases: Vec<(u32, u32)> = plan
                .entries
                .iter()
                .enumerate()
                .map(|(i, &entry)| (entry as u32, case_labels[i]))
                .collect();
            self.b.selection_merge(switch_merge);
            self.b.switch(cur_pc, default_lbl, &cases);

            for (i, body) in plan.bodies.iter().enumerate() {
                self.b.label(case_labels[i]);
                self.invalidate_cache();
                self.emit_sm_region(body, pc_var, switch_merge, None)?;
            }

            self.b.label(default_lbl);
            self.b.store(pc_var, end_pc);
            self.b.branch(switch_merge);

            self.b.label(switch_merge);
            self.b.branch(loop_cont);
        } else {
            let mut buckets: BTreeMap<u32, Vec<(u32, usize)>> = BTreeMap::new();
            for (idx, &entry) in plan.entries.iter().enumerate() {
                let pc = entry as u32;
                buckets.entry(pc >> 6).or_default().push((pc, idx));
            }
            let c6 = self.b.const_u32(6);
            let bucket_id = self
                .b
                .emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[cur_pc, c6]);
            let outer_merge = self.b.alloc_id();
            let outer_default = self.b.alloc_id();
            let bucket_keys: Vec<u32> = buckets.keys().copied().collect();
            let bucket_labels: Vec<u32> = (0..bucket_keys.len()).map(|_| self.b.alloc_id()).collect();
            let outer_cases: Vec<(u32, u32)> = bucket_keys
                .iter()
                .copied()
                .zip(bucket_labels.iter().copied())
                .collect();
            self.b.selection_merge(outer_merge);
            self.b.switch(bucket_id, outer_default, &outer_cases);

            for (b_idx, b_key) in bucket_keys.iter().enumerate() {
                let group = &buckets[b_key];
                let inner_merge = self.b.alloc_id();
                let inner_default = self.b.alloc_id();
                let inner_labels: Vec<u32> = (0..group.len()).map(|_| self.b.alloc_id()).collect();
                let inner_cases: Vec<(u32, u32)> = group
                    .iter()
                    .enumerate()
                    .map(|(j, &(pc, _))| (pc, inner_labels[j]))
                    .collect();

                self.b.label(bucket_labels[b_idx]);
                self.b.selection_merge(inner_merge);
                self.b.switch(cur_pc, inner_default, &inner_cases);

                for (j, &(_, region_idx)) in group.iter().enumerate() {
                    self.b.label(inner_labels[j]);
                    self.invalidate_cache();
                    self.emit_sm_region(&plan.bodies[region_idx], pc_var, inner_merge, None)?;
                }

                self.b.label(inner_default);
                self.b.store(pc_var, end_pc);
                self.b.branch(inner_merge);

                self.b.label(inner_merge);
                self.b.branch(outer_merge);
            }

            self.b.label(outer_default);
            self.b.store(pc_var, end_pc);
            self.b.branch(outer_merge);

            self.b.label(outer_merge);
            self.b.branch(loop_cont);
        }

        self.b.label(loop_cont);
        self.b.branch(loop_hdr);

        self.b.label(loop_merge);
        self.invalidate_cache();
        self.emit_epilogue_return();

        Ok(())
    }

    fn compute_block_unmasked_vgprs(
        &self,
        blk: &BasicBlock,
        insts: &[Instruction],
        exec_state_in: Option<&super::execflow::ExecState>,
        reductions: &HashMap<usize, super::reduce::Act>,
    ) -> Option<Vec<[u64; 4]>> {
        if !self.nvidia_shapes
            || !self.cfg.modifies_exec
            || self.cfg.uses_dynamic_vgprs
            || self.harness.is_some()
            || self.opts.probe.is_some()
            || insts.is_empty()
        {
            return None;
        }
        let pixel = self.opts.stage == ShaderStage::Pixel;
        let mut exec_all_at = vec![false; insts.len()];
        if let Some(st_in) = exec_state_in {
            let mut st = st_in.clone();
            for (k, inst) in insts.iter().enumerate() {
                exec_all_at[k] = st.exec == super::execflow::ALL;
                st.step(inst, self.wave64, pixel);
            }
        }
        let mut live_v = self
            .vgpr_live_out
            .get(blk.id)
            .copied()
            .unwrap_or([true; 256]);
        let mut obs = if let Some(&mask) = self.vgpr_obs_out.get(blk.id) {
            std::array::from_fn(|v| (mask[v >> 6] >> (v & 63)) & 1 != 0)
        } else {
            live_v
        };
        let mut out = vec![[0u64; 4]; insts.len()];
        for k in (0..insts.len()).rev() {
            let mut bits = [0u64; 4];
            for (v, &is_obs) in obs.iter().enumerate() {
                if !is_obs {
                    bits[v >> 6] |= 1u64 << (v & 63);
                }
            }
            out[k] = bits;

            let inst = &insts[k];
            let name = inst.name().unwrap_or("");
            let fields = inst.fields(self.wave64);

            let mut sr = [false; 128];
            let mut sw = [false; 128];
            super::cfg::collect_sgpr_rw(&fields, name, &mut sr, &mut sw);
            let exec_written = sw[126]
                || (self.wave64 && sw[127])
                || name.starts_with("v_cmpx_")
                || name.contains("saveexec")
                || name.contains("wrexec");
            if exec_written && !super::execflow::is_strict_exec_shrink(&fields, name) {
                for v in 0..256 {
                    obs[v] |= live_v[v];
                }
            }

            let mut vr = [false; 256];
            let mut vk = [false; 256];
            super::cfg::collect_vgpr_liveness_rw(inst, &fields, name, true, &mut vr, &mut vk);
            let cross = reductions.contains_key(&k)
                || super::execflow::is_cross_lane_vgpr_read(inst, &fields, name, pixel);
            for v in 0..256 {
                if vk[v] {
                    if !obs[v] || exec_all_at[k] {
                        live_v[v] = false;
                        obs[v] = false;
                    } else {
                        live_v[v] = true;
                        obs[v] = true;
                    }
                }
                if vr[v] {
                    live_v[v] = true;
                    if cross {
                        obs[v] = true;
                    }
                }
            }
        }
        Some(out)
    }

    fn branchless_lane_region_saved_vgprs(
        &self,
        insts: &[Instruction],
        plan: &super::execflow::RegionPlan,
        unmasked: Option<&[[u64; 4]]>,
    ) -> Option<Vec<u8>> {
        if !self.nvidia_shapes
            || self.harness.is_some()
            || self.opts.probe.is_some()
            || self.vgpr_array_var.is_some()
            || self.lane_gate.is_some()
        {
            return None;
        }
        const MAX_SAVED_VGPRS: usize = 24;
        let coop_splits = self.w64.active() && self.w64_yield_splits_blocks();
        // When paired wave64 yields can split blocks (`coop_yield` / `w64_hoist_yield`), any
        // hoisted instruction (including `Sop1` ballot producers such as `s_wqm_b32`/`s_wqm_b64`)
        // could split blocks mid-region and break dominance of saved pre-region VGPRs.
        if coop_splits && !plan.hoisted.is_empty() {
            return None;
        }
        // `plan.hoisted` may contain cross-lane or VGPR-writing ops (`ds_swizzle`, `ds_bpermute`,
        // independent DPP, `v_readlane`, `v_permlane*`, etc.); only plain SALU/SMEM hoists can
        // safely execute inside the unmasked deferred-select span `i..plan.end`.
        for &h in &plan.hoisted {
            match insts[h].encoding {
                Encoding::Sop1
                | Encoding::Sop2
                | Encoding::Sopc
                | Encoding::Sopk
                | Encoding::Sopp
                | Encoding::Smem => {}
                _ => return None,
            }
        }
        let mut written_mask = [0u64; 4];
        let mut last_write_unmasked = [0u64; 4];
        for &r in &plan.region {
            let inst = &insts[r];
            let name = inst.name().unwrap_or("");
            let fields = inst.fields(self.wave64);
            match inst.encoding {
                Encoding::Vintrp => {}
                Encoding::Vop1 | Encoding::Vop2 | Encoding::Vopc | Encoding::Vop3 | Encoding::Vop3p => {
                    if name.starts_with("v_movrel")
                        || name.starts_with("v_swaprel")
                        || matches!(
                            name,
                            "v_readlane_b32"
                                | "v_readfirstlane_b32"
                                | "v_writelane_b32"
                                | "v_permlane16_b32"
                                | "v_permlanex16_b32"
                        )
                    {
                        return None;
                    }
                    if let Fields::Valu(v) = &fields {
                        if v.dpp.is_some() {
                            return None;
                        }
                    } else {
                        return None;
                    }
                }
                _ => return None,
            }
            if coop_splits {
                let mut sr = [false; 128];
                let mut sw = [false; 128];
                super::cfg::collect_sgpr_rw(&fields, name, &mut sr, &mut sw);
                if sw.iter().any(|&b| b) {
                    return None;
                }
            }
            let unm = unmasked.and_then(|t| t.get(r));
            let mut vr = [false; 256];
            let mut vk = [false; 256];
            super::cfg::collect_vgpr_liveness_rw(inst, &fields, name, true, &mut vr, &mut vk);
            let mut mark_v = |v: usize| -> bool {
                if v < 256 {
                    if self.is_shared_vgpr(v as u8) {
                        return false;
                    }
                    written_mask[v >> 6] |= 1u64 << (v & 63);
                    let is_unm = unm.is_some_and(|b| (b[v >> 6] >> (v & 63)) & 1 != 0);
                    if is_unm {
                        last_write_unmasked[v >> 6] |= 1u64 << (v & 63);
                    } else {
                        last_write_unmasked[v >> 6] &= !(1u64 << (v & 63));
                    }
                }
                true
            };
            for (v, &killed) in vk.iter().enumerate() {
                if killed && !mark_v(v) {
                    return None;
                }
            }
            let mut mark_op = |op: &Operand| -> bool {
                if let Operand::Vector { reg, dwords } = *op {
                    for k in 0..dwords.max(1) {
                        if !mark_v(usize::from(reg) + usize::from(k)) {
                            return false;
                        }
                    }
                }
                true
            };
            match &fields {
                Fields::Valu(v) => {
                    if let Some(d) = &v.dst
                        && !mark_op(d)
                    {
                        return None;
                    }
                    if name == "v_swap_b32" {
                        for s in &v.src {
                            if !mark_op(s) {
                                return None;
                            }
                        }
                    }
                }
                Fields::Vintrp { dst, .. } => {
                    let ok = mark_op(dst);
                    if !ok {
                        return None;
                    }
                }
                _ => {}
            }
        }
        let mut saved = Vec::new();
        for word in 0..4 {
            let mut need = written_mask[word] & !last_write_unmasked[word];
            while need != 0 {
                let bit = need.trailing_zeros() as usize;
                saved.push((word * 64 + bit) as u8);
                need &= need - 1;
            }
        }
        if saved.len() > MAX_SAVED_VGPRS {
            return None;
        }
        Some(saved)
    }

    fn compute_block_sgpr_mask_uses(
        &self,
        blk: &BasicBlock,
        insts: &[Instruction],
    ) -> Option<(Vec<[SgprMaskUse; 128]>, Vec<bool>, Vec<bool>)> {
        if !self.lane_bool_elision_enabled() {
            return None;
        }
        // Paired-compute `lower_block_inst_slice` passes a truncated prefix of `blk.insts`
        // with the full block's `id` and `term`; skip elision when live-out does not match
        // the slice boundary.
        if self
            .cfg
            .blocks
            .get(blk.id)
            .is_none_or(|orig| orig.insts.len() != blk.insts.len())
        {
            return None;
        }
        let n = insts.len();
        let can_use_exec_bit = self.can_use_exec_lane_bool();
        // Forward pass: track which SGPRs are guaranteed to have a cached lane-bool in
        // `lane_bool_cache` so SALU boolean mask ops can safely read them without ballots.
        let mut avail = [false; 128];
        let mut salu_eligible = vec![false; n];
        for (k, inst) in insts.iter().enumerate() {
            let name = inst.name().unwrap_or("");
            let fields = inst.fields(self.wave64);
            if name.starts_with("s_movrel") || name.starts_with("s_set_gpr_idx") {
                avail.fill(false);
                continue;
            }
            let mut sr = [false; 128];
            let mut sw = [false; 128];
            super::cfg::collect_liveness_rw(inst, &fields, name, self.wave64, &mut sr, &mut sw);
            if let Some(c) = lane_mask_dst_sgpr(inst, self.wave64) {
                for (r, &w) in sw.iter().enumerate() {
                    if w {
                        avail[r] = false;
                        if self.wave64 && r > 0 {
                            avail[r - 1] = false;
                        }
                    }
                }
                let ci = usize::from(c);
                if self.wave64 {
                    if ci > 0 {
                        avail[ci - 1] = false;
                    }
                    if ci + 1 < 128 {
                        avail[ci + 1] = false;
                    }
                }
                avail[ci] = true;
                continue;
            }
            if let Some((_kind, dst, s0, s1)) = salu_bool_dst_and_srcs(inst, self.wave64)
                && let Some(u0) = operand_has_lane_bool(&s0, &avail, self.wave64, can_use_exec_bit)
                && let Some(u1) = match s1 {
                    Some(op) => operand_has_lane_bool(&op, &avail, self.wave64, can_use_exec_bit),
                    None => Some(false),
                }
                && (u0 || u1)
            {
                salu_eligible[k] = true;
                let d = usize::from(dst);
                avail[d] = false;
                if self.wave64 {
                    if d > 0 {
                        avail[d - 1] = false;
                    }
                    if d + 1 < 128 {
                        avail[d + 1] = false;
                    }
                }
                avail[d] = true;
                continue;
            }
            for (r, &w) in sw.iter().enumerate() {
                if w {
                    avail[r] = false;
                    if self.wave64 && r > 0 {
                        avail[r - 1] = false;
                    }
                }
            }
        }

        // Backward pass: start from exact inter-block SGPR/SCC liveness + block terminator reads.
        let mut uses = vec![[SgprMaskUse::LiveScalar; 128]; n + 1];
        let mut elide_salu = vec![false; n];
        let mut cache_salu = vec![false; n];
        // Track downstream lane-bit demand by pair base (`b` for `(b, b+1)` in wave64, `b` in wave32).
        let mut lane_pair_live = [false; 128];
        let mut cur = if let Some(live_out) = self.sgpr_live_out.get(blk.id) {
            std::array::from_fn(|r| {
                if live_out[r] {
                    SgprMaskUse::LiveScalar
                } else {
                    SgprMaskUse::Dead
                }
            })
        } else if matches!(blk.term, super::cfg::Terminator::End) {
            [SgprMaskUse::Dead; 128]
        } else {
            [SgprMaskUse::LiveScalar; 128]
        };
        let mut scc_live = self
            .scc_live_out
            .get(blk.id)
            .copied()
            .unwrap_or(!matches!(blk.term, super::cfg::Terminator::End));
        match blk.term {
            super::cfg::Terminator::Branch { cond_op, .. } => match cond_op {
                "s_cbranch_scc0" | "s_cbranch_scc1" => scc_live = true,
                "s_cbranch_vccz" | "s_cbranch_vccnz" => {
                    cur[106] = SgprMaskUse::LiveScalar;
                    if self.wave64 {
                        cur[107] = SgprMaskUse::LiveScalar;
                    }
                }
                "s_cbranch_execz" | "s_cbranch_execnz" => {
                    cur[126] = SgprMaskUse::LiveScalar;
                    if self.wave64 {
                        cur[127] = SgprMaskUse::LiveScalar;
                    }
                }
                _ => {}
            },
            super::cfg::Terminator::IndirectJump { src_sgpr } => {
                for k in 0..2u8 {
                    let c = usize::from(src_sgpr.saturating_add(k));
                    if c < 128 {
                        cur[c] = SgprMaskUse::LiveScalar;
                    }
                }
            }
            super::cfg::Terminator::Call { .. }
            | super::cfg::Terminator::Jump(_)
            | super::cfg::Terminator::End => {}
        }
        uses[n] = cur;
        for k in (0..n).rev() {
            let inst = &insts[k];
            let name = inst.name().unwrap_or("");
            let fields = inst.fields(self.wave64);
            if name.starts_with("s_movrel") || name.starts_with("s_set_gpr_idx") {
                cur.fill(SgprMaskUse::LiveScalar);
                lane_pair_live.fill(false);
                scc_live = true;
                uses[k] = cur;
                continue;
            }
            let mut sr = [false; 128];
            let mut sw = [false; 128];
            let (reads_scc, writes_scc) =
                super::cfg::collect_liveness_rw(inst, &fields, name, self.wave64, &mut sr, &mut sw);
            // In wave64, a write touching only one half of a live lane-mask pair invalidates
            // `lane_bool_cache[b]` at runtime, forcing downstream lane-bit consumers to reload
            // both halves from scalar storage. Promote both halves to `LiveScalar` so neither
            // this instruction nor the surviving half's producer elides scalar storage.
            if self.wave64 {
                for b in 0..127 {
                    if lane_pair_live[b] && sw[b] != sw[b + 1] {
                        uses[k + 1][b] = SgprMaskUse::LiveScalar;
                        uses[k + 1][b + 1] = SgprMaskUse::LiveScalar;
                        cur[b] = SgprMaskUse::LiveScalar;
                        cur[b + 1] = SgprMaskUse::LiveScalar;
                        lane_pair_live[b] = false;
                    }
                }
            }
            let mut cache_salu_srcs: Option<(Operand, Option<Operand>)> = None;
            if salu_eligible[k]
                && let Some((kind, dst, s0, s1)) = salu_bool_dst_and_srcs(inst, self.wave64)
            {
                let d = usize::from(dst);
                let lo_use = cur[d];
                let hi_use = if self.wave64 {
                    cur[d + 1]
                } else {
                    SgprMaskUse::Dead
                };
                if lo_use != SgprMaskUse::LiveScalar
                    && hi_use != SgprMaskUse::LiveScalar
                    && (!kind.writes_scc() || !scc_live)
                {
                    elide_salu[k] = true;
                    cur[d] = SgprMaskUse::Dead;
                    lane_pair_live[d] = false;
                    if self.wave64 {
                        cur[d + 1] = SgprMaskUse::Dead;
                        lane_pair_live[d + 1] = false;
                    }
                    let mut mark_src = |op: Operand| {
                        if let Operand::Scalar { code, .. } = op {
                            let c = usize::from(code & 0x7F);
                            if code == 126 {
                                cur[126] = SgprMaskUse::LiveScalar;
                                if self.wave64 {
                                    cur[127] = SgprMaskUse::LiveScalar;
                                }
                            } else if c < 108 && (!self.wave64 || c < 107) {
                                lane_pair_live[c] = true;
                                if cur[c] == SgprMaskUse::Dead {
                                    cur[c] = SgprMaskUse::LaneBitOnly;
                                }
                                if self.wave64 && cur[c + 1] == SgprMaskUse::Dead {
                                    cur[c + 1] = SgprMaskUse::LaneBitOnly;
                                }
                            }
                        }
                    };
                    mark_src(s0);
                    if let Some(op1) = s1 {
                        mark_src(op1);
                    }
                    uses[k] = cur;
                    continue;
                }
                if lane_pair_live[d] {
                    cache_salu[k] = true;
                    cache_salu_srcs = Some((s0, s1));
                }
            }
            for (r, &w) in sw.iter().enumerate() {
                if w {
                    cur[r] = SgprMaskUse::Dead;
                    lane_pair_live[r] = false;
                }
            }
            if writes_scc {
                scc_live = false;
            }
            if reads_scc {
                scc_live = true;
            }
            if let Some((s0, s1)) = cache_salu_srcs {
                // Propagate cache demand to SALU sources after killing `sw` so in-place ops
                // like `s_and_b64 s[4:5], s[4:5], s[6:7]` keep `lane_pair_live[4]` live.
                for op in std::iter::once(s0).chain(s1) {
                    if let Operand::Scalar { code, .. } = op {
                        let c = usize::from(code & 0x7F);
                        if c < 108 && (!self.wave64 || c < 107) {
                            lane_pair_live[c] = true;
                        }
                    }
                }
            }
            let lane_bit_reg = super::execflow::lane_mask_bit_src(&fields, name);
            let mut non_mask_scalar_read = [false; 128];
            if lane_bit_reg.is_some()
                && let Fields::Valu(v) = &fields
            {
                let mut mark_non_mask = |op: &Operand| match *op {
                    Operand::Scalar { code, dwords } => {
                        let c = code & 0x7F;
                        for d in 0..dwords.max(1) {
                            let idx = usize::from(c) + usize::from(d);
                            if idx < 128 {
                                non_mask_scalar_read[idx] = true;
                            }
                        }
                    }
                    Operand::Const(251) => {
                        non_mask_scalar_read[106] = true;
                        if self.wave64 {
                            non_mask_scalar_read[107] = true;
                        }
                    }
                    Operand::Const(252) => {
                        non_mask_scalar_read[126] = true;
                        if self.wave64 {
                            non_mask_scalar_read[127] = true;
                        }
                    }
                    _ => {}
                };
                if name.starts_with("v_div_fmas_") {
                    for s in &v.src {
                        mark_non_mask(s);
                    }
                } else {
                    for s in v.src.iter().take(2) {
                        mark_non_mask(s);
                    }
                }
            }
            if let Some(mb) = lane_bit_reg {
                let m = usize::from(mb);
                if m < 108 && (!self.wave64 || m < 107) {
                    lane_pair_live[m] = true;
                }
            }
            for (r, &rd) in sr.iter().enumerate() {
                if !rd {
                    continue;
                }
                let is_lane_only = lane_bit_reg.is_some_and(|mb| {
                    (r == usize::from(mb) || (self.wave64 && r == usize::from(mb) + 1))
                        && !non_mask_scalar_read[r]
                });
                if is_lane_only {
                    if cur[r] == SgprMaskUse::Dead {
                        cur[r] = SgprMaskUse::LaneBitOnly;
                    }
                } else {
                    cur[r] = SgprMaskUse::LiveScalar;
                }
            }
            uses[k] = cur;
        }
        Some((uses, elide_salu, cache_salu))
    }

    fn lane_bool_mode_for(
        &self,
        inst: &Instruction,
        use_after: &[SgprMaskUse; 128],
    ) -> LaneBoolMode {
        let Some(c) = lane_mask_dst_sgpr(inst, self.wave64) else {
            return LaneBoolMode::FullBallot;
        };
        let lo_use = use_after[usize::from(c)];
        let hi_use = if self.wave64 {
            use_after[usize::from(c) + 1]
        } else {
            SgprMaskUse::Dead
        };
        if lo_use != SgprMaskUse::LiveScalar && hi_use != SgprMaskUse::LiveScalar {
            LaneBoolMode::LocalOnly
        } else {
            LaneBoolMode::FullBallot
        }
    }

    pub(crate) fn lower_block_body(&mut self, blk: &BasicBlock) -> Result<(), SpirvError> {
        let _tally = super::op_tally::op(super::op_tally::OUTSIDE);
        self.last_block = Some(blk.id);
        if let Some(&qidx) = self.rq.by_header.get(&blk.id) {
            let _tally = super::op_tally::structure(super::op_tally::OUTSIDE, "ray query");
            self.emit_ray_query(qidx)?;
            return Ok(());
        }
        self.emit_rq_merge_snapshot(blk.id);
        let prev_rq_block = self.rq_cur_block.replace(blk.id);
        if self.w64.plan.needs_lds_sync {
            let (w, r) = self.w64_lds_in.get(blk.id).copied().unwrap_or((false, false));
            self.w64_lds_written = w;
            self.w64_lds_read = r;
        }
        let mut state = self.exec_in.get(blk.id).cloned();
        let pixel = self.opts.stage == ShaderStage::Pixel;
        let hoisted = if self.nvidia_shapes {
            let uniform_mesh_outputs = self.opts.stage == ShaderStage::Mesh
                && !self.ngg()
                && self.mesh_outputs_set;
            hoist_output_exports(&blk.insts, self.wave64, uniform_mesh_outputs)
        } else {
            None
        };
        let insts: &[Instruction] = hoisted.as_deref().unwrap_or(&blk.insts);
        let fine = self.harness_fine(blk);
        let reductions = super::reduce::plan(insts, self.wave64);
        let unmasked = self.compute_block_unmasked_vgprs(blk, insts, state.as_ref(), &reductions);
        let sgpr_mask_plan = self.compute_block_sgpr_mask_uses(blk, insts);
        let sgpr_mask_uses = sgpr_mask_plan.as_ref().map(|(u, _, _)| u.as_slice());
        let elide_salu = sgpr_mask_plan.as_ref().map(|(_, e, _)| e.as_slice());
        let cache_salu = sgpr_mask_plan.as_ref().map(|(_, _, c)| c.as_slice());
        self.lane_bool_cache.clear();
        self.lane_bool_pass_active = sgpr_mask_plan.is_some();
        self.cur_lane_bool_mode = LaneBoolMode::FullBallot;
        self.cur_elide_salu_bool = false;
        self.cur_cache_salu_bool = false;
        let each_probe = match self.opts.probe {
            Some(super::Probe::Compute(p)) if !matches!(p.group, super::ProbeGroup::X(_))
                && self.harness.is_none() && self.opts.stage == ShaderStage::Compute => Some(p),
            _ => None,
        };
        self.reductions.clear();
        let mut i = 0;
        while i < insts.len() {
            self.exec_nonempty = state.as_ref().is_some_and(|s| s.exec_nonempty());
            let all = state
                .as_ref()
                .is_some_and(|s| s.exec == super::execflow::ALL);
            if self.cfg.modifies_exec
                && !all
                && let Some(plan) = super::execflow::plan_region(
                    insts,
                    i,
                    self.wave64,
                    self.quads,
                    self.w64.plan.needs_lds_sync,
                    self.w64.active(),
                    self.w64.active() || self.nvidia_shapes,
                )
                && !(i..plan.end).any(|k| reductions.contains_key(&k))
                && !each_probe.is_some_and(|p| insts[i..plan.end].iter().any(|inst| inst.offset == p.after as usize))
            {
                self.close_fused_group();
                self.flush_pending_rfl();
                if let Some(saved_regs) =
                    self.branchless_lane_region_saved_vgprs(insts, &plan, unmasked.as_deref())
                {
                    let active = (!saved_regs.is_empty()).then(|| self.exec_active());
                    let saved_vals: Vec<(u8, u32)> = saved_regs
                        .into_iter()
                        .map(|reg| (reg, self.read_vgpr(reg)))
                        .collect();
                    for (k, inst) in insts.iter().enumerate().take(plan.end).skip(i) {
                        self.exec_all = false;
                        self.unmasked_vgprs = Some([!0u64; 4]);
                        self.fused_grouping = true;
                        self.cur_lane_bool_mode = sgpr_mask_uses
                            .map_or(LaneBoolMode::FullBallot, |u| self.lane_bool_mode_for(inst, &u[k + 1]));
                        self.cur_elide_salu_bool = elide_salu.is_some_and(|e| e[k]);
                        self.cur_cache_salu_bool = cache_salu.is_some_and(|c| c[k]);
                        let r = self.lower_inst(inst);
                        self.cur_lane_bool_mode = LaneBoolMode::FullBallot;
                        self.cur_elide_salu_bool = false;
                        self.cur_cache_salu_bool = false;
                        self.fused_grouping = false;
                        self.unmasked_vgprs = None;
                        r?;
                        if let Some(s) = state.as_mut() {
                            s.step(inst, self.wave64, pixel);
                        }
                    }
                    self.close_fused_group();
                    self.flush_pending_rfl();
                    if let Some(active) = active {
                        let u32_ty = self.b.ty_u32();
                        for (reg, old) in saved_vals {
                            let new = self.read_vgpr(reg);
                            if new != old {
                                let merged = self.b.select(u32_ty, active, new, old);
                                self.write_vgpr_raw(reg, merged);
                            }
                        }
                    }
                    if fine {
                        let at = insts[plan.end - 1].offset as u32;
                        self.harness_mark(at, at);
                    }
                    i = plan.end;
                    continue;
                }
                self.unmasked_vgprs = None;
                self.lower_region_divergent(insts, &plan, sgpr_mask_uses, elide_salu, cache_salu)?;
                if let Some(s) = state.as_mut() {
                    for inst in &insts[i..plan.end] {
                        s.step(inst, self.wave64, pixel);
                    }
                }
                if fine {
                    let at = insts[plan.end - 1].offset as u32;
                    self.harness_mark(at, at);
                }
                i = plan.end;
                continue;
            }
            self.exec_all = all;
            self.unmasked_vgprs = if all {
                None
            } else {
                unmasked.as_ref().map(|t| t[i])
            };
            let reduction = reductions.get(&i).copied();
            if reduction.is_some() {
                self.close_fused_group();
                self.flush_pending_rfl();
            }
            self.fused_grouping = reduction.is_none();
            self.cur_lane_bool_mode = sgpr_mask_uses
                .map_or(LaneBoolMode::FullBallot, |u| self.lane_bool_mode_for(&insts[i], &u[i + 1]));
            self.cur_elide_salu_bool = elide_salu.is_some_and(|e| e[i]);
            self.cur_cache_salu_bool = cache_salu.is_some_and(|c| c[i]);
            let r = self.lower_with_reductions(&insts[i], reduction);
            self.cur_lane_bool_mode = LaneBoolMode::FullBallot;
            self.cur_elide_salu_bool = false;
            self.cur_cache_salu_bool = false;
            self.fused_grouping = false;
            self.exec_all = false;
            self.unmasked_vgprs = None;
            r?;
            if let Some(probe) = each_probe.filter(|p| p.after as usize == insts[i].offset) {
                self.close_fused_group();
                self.flush_pending_rfl();
                self.probe(&probe);
            }
            if fine {
                let at = insts[i].offset as u32;
                self.harness_mark(at, at);
            }
            if let Some(s) = state.as_mut() {
                s.step(&insts[i], self.wave64, pixel);
            }
            i += 1;
        }
        self.exec_nonempty = false;
        self.close_fused_group();
        self.flush_pending_rfl();
        self.lane_bool_cache.clear();
        self.lane_bool_pass_active = false;
        self.cur_lane_bool_mode = LaneBoolMode::FullBallot;
        self.cur_elide_salu_bool = false;
        self.cur_cache_salu_bool = false;
        if self.harness.is_some() {
            self.harness_trace(blk);
        }
        self.rq_cur_block = prev_rq_block;
        Ok(())
    }

    fn lower_region_divergent(
        &mut self,
        insts: &[Instruction],
        plan: &super::execflow::RegionPlan,
        sgpr_mask_uses: Option<&[[SgprMaskUse; 128]]>,
        elide_salu: Option<&[bool]>,
        cache_salu: Option<&[bool]>,
    ) -> Result<(), SpirvError> {
        for &h in &plan.hoisted {
            self.cur_elide_salu_bool = elide_salu.is_some_and(|e| e[h]);
            self.cur_cache_salu_bool = cache_salu.is_some_and(|c| c[h]);
            let r = self.lower_inst(&insts[h]);
            self.cur_elide_salu_bool = false;
            self.cur_cache_salu_bool = false;
            r?;
        }
        self.flush_pending_rfl();
        let _tally = super::op_tally::structure(super::op_tally::OUTSIDE, "exec region");
        let active = self.exec_active();
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        let head_lbl = self.b.current_label();
        let dom = self.can_propagate_dom_cache();
        let saved = dom.then(|| self.cache.clone());
        let saved_lane_bools = self.lane_bool_cache.clone();
        self.region_local_killed.clear();
        self.b.selection_merge_lanes(merge_lbl);
        self.b.branch_cond(active, then_lbl, merge_lbl);
        self.b.label(then_lbl);
        if let Some(ref s) = saved {
            self.cache = s.clone();
            self.sbuffer_vsharp_cache.clear();
            self.flushed_f32.clear();
            self.push_written_track();
        } else {
            self.invalidate_cache();
        }
        self.in_region = true;
        self.exec_all = true;
        // Precompute the last write index in `plan.region` for each lane-mask SGPR so
        // intermediate writes inside the region stay `LocalOnly` while a region-exiting
        // `LaneBitOnly` write gets `RegionPhiOnly`.
        let mut last_write_pos = [None::<usize>; 128];
        if sgpr_mask_uses.is_some() {
            for (pos, &r) in plan.region.iter().enumerate() {
                if let Some(c) = lane_mask_dst_sgpr(&insts[r], self.wave64) {
                    last_write_pos[usize::from(c)] = Some(pos);
                    if self.wave64 {
                        last_write_pos[usize::from(c) + 1] = Some(pos);
                    }
                }
            }
        }
        let mut result = Ok(());
        for (pos, &r) in plan.region.iter().enumerate() {
            self.fused_grouping = true;
            self.cur_lane_bool_mode = match sgpr_mask_uses {
                Some(uses) => match lane_mask_dst_sgpr(&insts[r], self.wave64) {
                    Some(c) => {
                        let lo_after = uses[r + 1][usize::from(c)];
                        let hi_after = if self.wave64 {
                            uses[r + 1][usize::from(c) + 1]
                        } else {
                            SgprMaskUse::Dead
                        };
                        if lo_after == SgprMaskUse::LiveScalar || hi_after == SgprMaskUse::LiveScalar {
                            LaneBoolMode::FullBallot
                        } else if lo_after == SgprMaskUse::Dead && hi_after == SgprMaskUse::Dead {
                            LaneBoolMode::LocalOnly
                        } else {
                            let is_last = last_write_pos[usize::from(c)] == Some(pos)
                                && (!self.wave64 || last_write_pos[usize::from(c) + 1] == Some(pos));
                            let live_past_end = uses[plan.end][usize::from(c)] != SgprMaskUse::Dead
                                || (self.wave64 && uses[plan.end][usize::from(c) + 1] != SgprMaskUse::Dead);
                            if is_last && live_past_end {
                                LaneBoolMode::RegionPhiOnly
                            } else {
                                LaneBoolMode::LocalOnly
                            }
                        }
                    }
                    None => LaneBoolMode::FullBallot,
                },
                None => LaneBoolMode::FullBallot,
            };
            result = self.lower_inst(&insts[r]);
            self.cur_lane_bool_mode = LaneBoolMode::FullBallot;
            self.fused_grouping = false;
            if result.is_err() {
                break;
            }
        }
        self.close_fused_group();
        self.in_region = false;
        self.exec_all = false;
        self.region_ballots.clear();
        let then_written = saved.is_some().then(|| self.pop_written_track());
        result?;
        if let Some(code) = self.region_unmapped.take() {
            return Err(SpirvError::Lowering(format!(
                "s{code} written inside a divergent region by an instruction that is not a lane mask"
            )));
        }
        let pending = std::mem::take(&mut self.region_pending);
        let killed = std::mem::take(&mut self.region_local_killed);
        let pixel = self.opts.stage == ShaderStage::Pixel
            && self.opts.target.gfx == super::HostGfx::Gfx12
            && self.opts.target.native_lanes()
            && self.harness.is_none()
            && self.opts.probe.is_none()
            && self.opts.card_check.is_none()
            && self.opts.card_range.is_none()
            && !self.rq.is_active();
        let remask = !(self.ray_lane_predicates || pixel)
            || pending.contains_key(&126)
            || pending.contains_key(&127);
        let bool_ty = self.b.ty_bool();
        let mut unique_preds: Vec<u32> = Vec::new();
        for &(pred_val, _, _, _) in pending.values() {
            if !unique_preds.contains(&pred_val) {
                unique_preds.push(pred_val);
            }
        }
        let tail_lbl = self.b.current_label();
        self.b.branch(merge_lbl);
        self.b.label(merge_lbl);
        if let Some(s) = saved {
            self.restore_dom_cache(s, &then_written.unwrap_or_default());
        } else {
            self.invalidate_cache();
        }
        self.lane_bool_cache = saved_lane_bools;
        for c in killed {
            self.lane_bool_cache.remove(&c);
            if self.wave64 && c > 0 {
                self.lane_bool_cache.remove(&(c - 1));
            }
        }
        for &c in pending.keys() {
            self.lane_bool_cache.remove(&c);
            if self.wave64 && c > 0 {
                self.lane_bool_cache.remove(&(c - 1));
            }
        }
        let skipped = self.b.const_bool(false);
        let merged: Vec<(u32, u32)> = unique_preds
            .iter()
            .map(|&pred_val| {
                (
                    pred_val,
                    self.b.phi(bool_ty, &[(pred_val, tail_lbl), (skipped, head_lbl)]),
                )
            })
            .collect();
        let any_coop_yield = self.w64.active()
            && self.w64_yield_splits_blocks()
            && pending.values().any(|&(_, _, is_local, bool_only)| !bool_only && !is_local);
        if any_coop_yield {
            // Spill merged predicates into pooled `Function` vars so cooperative yields inside
            // `w64_ballot` never leave SSA values live across switch-case boundaries.
            let mut pred_spill: HashMap<u32, u32> = HashMap::new();
            for (idx, &(pred_val, phi_val)) in merged.iter().enumerate() {
                let var = self.alloc_region_coop_pred_var(idx);
                self.b.store(var, phi_val);
                pred_spill.insert(pred_val, var);
            }
            let u32_ty = self.b.ty_u32();
            let mut ballots: HashMap<(u32, bool), (u32, u32)> = HashMap::new();
            let mut coop_var_idx = 0usize;
            for (code, (pred_val, half, is_local, _)) in pending {
                let (lo_var, hi_var) = match ballots.get(&(pred_val, is_local)) {
                    Some(&vars) => vars,
                    None => {
                        let pred = self.b.load(bool_ty, pred_spill[&pred_val]);
                        let (lo, hi) = if is_local {
                            self.ballot_w64_local(pred, true)
                        } else {
                            let eff = if self.cfg.modifies_exec {
                                let act = self.exec_active();
                                self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[pred, act])
                            } else {
                                pred
                            };
                            self.w64_ballot(eff)
                        };
                        let (lv, hv) = self.alloc_region_coop_var_pair(coop_var_idx);
                        coop_var_idx += 1;
                        self.b.store(lv, lo);
                        self.b.store(hv, hi);
                        ballots.insert((pred_val, is_local), (lv, hv));
                        (lv, hv)
                    }
                };
                let val = self.b.load(u32_ty, if half == 0 { lo_var } else { hi_var });
                self.write_sgpr(code, val);
            }
            return Ok(());
        }
        let mut ballots: HashMap<(u32, bool), (u32, u32)> = HashMap::new();
        let mut cache_after_writes: Vec<(u8, u32)> = Vec::new();
        let cache_eligible = self.lane_bool_pass_active && sgpr_mask_uses.is_some();
        for (&code, &(pred_val, half, is_local, bool_only)) in &pending {
            let pred = merged
                .iter()
                .find(|&&(v, _)| v == pred_val)
                .map_or(skipped, |&(_, p)| p);
            if cache_eligible && half == 0 {
                let complete_pair = !self.wave64
                    || matches!(
                        pending.get(&code.saturating_add(1)),
                        Some(&(p2, 1, _, _)) if p2 == pred_val
                    );
                if complete_pair {
                    cache_after_writes.push((code, pred));
                }
            }
            if bool_only {
                continue;
            }
            let (lo, hi) = match ballots.get(&(pred_val, is_local)) {
                Some(&b) => b,
                None => {
                    let b = if is_local && self.w64.active() {
                        self.ballot_w64_local(pred, true)
                    } else if self.w64.active() {
                        let eff = if self.cfg.modifies_exec {
                            let act = self.exec_active();
                            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[pred, act])
                        } else {
                            pred
                        };
                        self.w64_ballot(eff)
                    } else {
                        self.ballot_lane_bool(pred, !self.nvidia_shapes && remask)
                    };
                    ballots.insert((pred_val, is_local), b);
                    b
                }
            };
            self.write_sgpr(code, if half == 0 { lo } else { hi });
        }
        // Populate `lane_bool_cache` only after all scalar writes complete so writing the
        // high half of a wave64 pair does not immediately evict the pair's low-half entry.
        for (code, pred) in cache_after_writes {
            self.lane_bool_cache.insert(code, pred);
        }
        Ok(())
    }

    pub(crate) fn lower_inst(&mut self, inst: &Instruction) -> Result<(), SpirvError> {
        let name = inst.name().ok_or_else(|| SpirvError::UnsupportedOpcode {
            offset: inst.offset,
            opcode: format!("{:?}:{:#x}", inst.encoding, inst.opcode),
        })?;
        let _tally = super::op_tally::op(name);
        let fields = inst.fields(self.wave64);
        if !self.fused_group.is_empty() && self.fused_group_must_close(name, &fields) {
            self.close_fused_group();
        }
        if !self.pending_rfl.is_empty()
            && !super::wave64::w64_inst_allows_pending_rfl(name)
        {
            self.flush_pending_rfl();
        }
        self.at = inst.offset as u32;
        self.valu_name = name;
        self.code_space = self.code.reads(inst.offset);
        self.space = if self.harness.is_some() {
            super::task::Space::Memory
        } else {
            self.plan.space(inst.offset)
        };
        if self.rq_cb_commit_capture.is_some() {
            self.flush_pending_rfl();
            self.rq_capture_callback_commit(inst.offset);
        }
        let lowered = if let Some(orig_blk) = self.rq_cb_orig_block.or(self.rq_cur_block)
            && let Some(&al) = self.rq.attr_loads.get(&(orig_blk, inst.offset))
        {
            self.flush_pending_rfl();
            self.emit_rq_attr_load(&fields, al)
        } else {
            self.lower_fields(inst, name, &fields)
        };
        self.code_space = false;
        self.space = super::task::Space::Memory;
        if let Some(super::Probe::Compute(probe)) = self.opts.probe
            && matches!(probe.group, super::ProbeGroup::X(_))
            && self.harness.is_none()
            && probe.after as usize == inst.offset
        {
            self.flush_pending_rfl();
            self.probe(&probe);
        }
        lowered
    }

    fn probe(&mut self, probe: &super::ComputeProbe) {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        // PS-safe probe head (B1 Step-0): fragment shaders have no
        // WorkgroupId/LocalInvocationIndex builtins - constant lane/x = 0
        // in Pixel stage (Group X(0) matches every invocation); Compute path
        // keeps the real builtins in original sequential order (Run42:
        // tuple-load order correlated with broken scalar probe reads).
        let (id, x, lane) = if self.opts.stage == ShaderStage::Pixel {
            let zero = self.b.const_u32(0);
            let uvec3_ty = self.b.ty_uvec3();
            let id = self.b.composite_construct(uvec3_ty, &[zero, zero, zero]);
            (id, zero, zero)
        } else {
            let id = self.load_workgroup_id();
            let x = self.b.composite_extract(u32_ty, id, 0);
            let lane = self.load_local_invocation_index();
            (id, x, lane)
        };
        let mine = match probe.group {
            super::ProbeGroup::X(group) => {
                let group = self.b.const_u32(group);
                self.b.emit_res(OP_I_EQUAL, bool_ty, &[x, group])
            }
            super::ProbeGroup::Each(_) | super::ProbeGroup::LiveX => {
                let zero = self.b.const_u32(0);
                let first = self.b.emit_res(OP_I_EQUAL, bool_ty, &[lane, zero]);
                let active = self.exec_active();
                self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[first, active])
            }
        };
        let (mine, live) = if matches!(probe.group, super::ProbeGroup::LiveX) {
            let pc = self.b.push_constants_var();
            let ptr_ty = self.b.ty_ptr(SC_PUSH_CONSTANT, u32_ty);
            let zero = self.b.const_u32(0);
            let address = [super::LIVE_PROBE_ADDRESS, super::LIVE_PROBE_ADDRESS + 1].map(|w| {
                let at = self.b.const_u32(w);
                let ptr = self.b.access_chain(ptr_ty, pc, &[zero, at]);
                self.b.load(u32_ty, ptr)
            });
            let ring = self.pack_u64(address[0], address[1]);
            let null = self.b.const_u64(0);
            let armed = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[ring, null]);
            let limit = self.b.const_u32(super::LIVE_PROBE_GROUPS);
            let bounded = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[x, limit]);
            let y = self.b.composite_extract(u32_ty, id, 1);
            let z = self.b.composite_extract(u32_ty, id, 2);
            let yz = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[y, z]);
            let first_slice = self.b.emit_res(OP_I_EQUAL, bool_ty, &[yz, zero]);
            let selected = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[first_slice, bounded]);
            let armed = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[armed, selected]);
            (self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[armed, mine]), Some(ring))
        } else {
            (mine, None)
        };
        let mut values = Vec::new();
        if matches!(probe.group, super::ProbeGroup::X(_)) {
            values.push(lane);
        } else if live.is_some() {
            let dims = self.num_workgroups();
            values.extend((0..3).map(|i| self.b.composite_extract(u32_ty, dims, i)));
        }
        for reg in probe.regs.iter().flatten() {
            values.push(match *reg {
                super::ProbeReg::Scalar(code) => self.read_sgpr(code),
                super::ProbeReg::Vector(reg) => self.read_vgpr(reg),
            });
        }
        let hit = self.b.alloc_id();
        let on = self.b.alloc_id();
        self.b.selection_merge(on);
        self.b.branch_cond(mine, hit, on);
        self.b.label(hit);
        let stride_log = self.b.const_u32(6);
        let one = self.b.const_u32(1);
        let (slot, first) = match probe.group {
            super::ProbeGroup::X(_) => {
                let ring = self.b.const_u64(probe.ring);
                let count = self.title_word(ring);
                let scope = self.b.const_u32(SCOPE_DEVICE);
                let order = self.b.const_u32(MEM_SEM_NONE);
                let seen = self.b.emit_res(OP_ATOMIC_I_ADD, u32_ty, &[count, scope, order, one]);
                let kept = self.b.const_u32(super::PROBE_KEPT - 1);
                let slot = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[seen, kept]);
                (slot, self.b.const_u64(probe.ring + 16))
            }
            super::ProbeGroup::Each([width, height, _]) => {
                let y = self.b.composite_extract(u32_ty, id, 1);
                let z = self.b.composite_extract(u32_ty, id, 2);
                let height = self.b.const_u32(height);
                let plane = self.b.emit_res(OP_I_MUL, u32_ty, &[z, height]);
                let row = self.b.emit_res(OP_I_ADD, u32_ty, &[plane, y]);
                let width = self.b.const_u32(width);
                let row = self.b.emit_res(OP_I_MUL, u32_ty, &[row, width]);
                let slot = self.b.emit_res(OP_I_ADD, u32_ty, &[row, x]);
                (slot, self.b.const_u64(probe.ring))
            }
            super::ProbeGroup::LiveX => (x, live.unwrap()),
        };
        let shifted = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[slot, stride_log]);
        let offset = self.b.emit_res(OP_U_CONVERT, u64_ty, &[shifted]);
        let entry = self.b.emit_res(OP_I_ADD, u64_ty, &[first, offset]);
        let records = !matches!(probe.group, super::ProbeGroup::X(_));
        let done = if records {
            let visits = self.card_word(entry);
            let count = if live.is_some() {
                let scope = self.b.const_u32(SCOPE_DEVICE);
                let order = self.b.const_u32(MEM_SEM_NONE);
                self.b.emit_res(OP_ATOMIC_I_ADD, u32_ty, &[visits, scope, order, one])
            } else {
                let count = self.b.load_aligned(u32_ty, visits, 4);
                let more = self.b.emit_res(OP_I_ADD, u32_ty, &[count, one]);
                self.b.store_aligned(visits, more, 4);
                count
            };
            let zero = self.b.const_u32(0);
            let first = self.b.emit_res(OP_I_EQUAL, bool_ty, &[count, zero]);
            let save = self.b.alloc_id();
            let done = self.b.alloc_id();
            self.b.selection_merge(done);
            self.b.branch_cond(first, save, done);
            self.b.label(save);
            Some(done)
        } else {
            None
        };
        for (k, v) in values.into_iter().enumerate() {
            let off = self.b.const_u64(4 * (k as u64 + u64::from(done.is_some())));
            let address = self.b.emit_res(OP_I_ADD, u64_ty, &[entry, off]);
            let to = if records { self.card_word(address) } else { self.title_word(address) };
            self.b.store_aligned(to, v, 4);
        }
        if let Some(done) = done {
            self.b.branch(done);
            self.b.label(done);
        }
        self.b.branch(on);
        self.b.label(on);
        self.invalidate_cache();
    }

    fn lower_fields(
        &mut self,
        inst: &Instruction,
        name: &'static str,
        fields: &Fields,
    ) -> Result<(), SpirvError> {
        match (&inst.encoding, fields) {
            (
                Encoding::Sop1 | Encoding::Sop2 | Encoding::Sopc | Encoding::Sopk,
                Fields::Sop { dst, src, imm },
            ) => self.lower_salu(inst, name, *dst, src, *imm),
            (Encoding::Sopp, Fields::Sopp { imm }) => self.lower_sopp(inst, name, *imm),
            (
                Encoding::Smem,
                Fields::Smem {
                    data,
                    base,
                    offset,
                    soffset,
                    cache,
                },
            ) => {
                if let Some(Operand::Scalar { code, dwords }) = data
                    && let Some(words) = self.task.meshlet.as_ref().and_then(|m| m.words(inst.offset))
                {
                    for (k, value) in words.into_iter().take(usize::from(*dwords)).enumerate() {
                        self.write_sgpr(*code + k as u8, value);
                    }
                    return Ok(());
                }
                self.coherent = cache.glc
                    || (self.resource_barrier_memory & MEM_SEM_UNIFORM_MEMORY != 0
                        && (name.starts_with("s_buffer_load_") || name.starts_with("s_buffer_store_")));
                let r = self.lower_smem(inst, name, *data, *base, *offset, *soffset);
                self.coherent = false;
                if r.is_ok() && !self.in_region && !self.guarded_formats.is_empty() {
                    self.prepare_guarded_format(inst.offset);
                }
                r
            }
            (
                Encoding::Vop1 | Encoding::Vop2 | Encoding::Vopc | Encoding::Vop3 | Encoding::Vop3p,
                Fields::Valu(v),
            ) => {
                if name.starts_with("v_interp_") && self.harness.is_some() {
                    self.harness_interp(name, fields);
                    Ok(())
                } else if name.starts_with("v_interp_") {
                    self.lower_interp(inst, name, fields)
                } else {
                    let r = self.lower_valu(inst, name, v);
                    self.lane_gate = None;
                    r
                }
            }
            (Encoding::Vintrp, Fields::Vintrp { .. }) if self.harness.is_some() => {
                self.harness_interp(name, fields);
                Ok(())
            }
            (Encoding::Vintrp, Fields::Vintrp { .. }) => self.lower_interp(inst, name, fields),
            (
                Encoding::Ds,
                Fields::Ds {
                    dst,
                    addr,
                    data,
                    offset0,
                    offset1,
                    gds,
                },
            ) => self.lower_ds(inst, name, *dst, *addr, data, *offset0, *offset1, *gds),
            (
                Encoding::Mubuf | Encoding::Mtbuf,
                Fields::Buffer {
                    data,
                    addr,
                    rsrc,
                    soffset,
                    offset,
                    offen,
                    idxen,
                    format,
                    lds,
                    cache,
                    ..
                },
            ) => {
                if let Some(source) = self.task.triangle
                    && source.site == inst.offset
                    && let (Some(value), Some(Operand::Vector { reg, .. })) = (source.value, *data)
                {
                    self.write_vgpr(reg, value);
                    return Ok(());
                }
                self.coherent = cache.glc
                    || (self.resource_barrier_memory & MEM_SEM_UNIFORM_MEMORY != 0
                        && (name.starts_with("buffer_load_")
                            || name.starts_with("buffer_store_")
                            || name.starts_with("tbuffer_load_")
                            || name.starts_with("tbuffer_store_")));
                let r = self.lower_buffer(
                    inst, name, *data, *addr, *rsrc, *soffset, *offset, *offen, *idxen, *format, *lds,
                );
                self.coherent = false;
                r
            }
            (Encoding::Mimg, Fields::Image { data, addr, rsrc, sampler, .. }) if self.harness.is_some() => {
                self.harness_image(inst, name, *data, addr, *rsrc, *sampler);
                Ok(())
            }
            (
                Encoding::Mimg,
                Fields::Image {
                    data,
                    addr,
                    rsrc,
                    sampler,
                    dmask,
                    dim,
                    unorm,
                    r128,
                    a16,
                    d16,
                    tfe,
                    lwe,
                    cache,
                },
            ) => {
                self.coherent = (name.starts_with("image_load") || name.starts_with("image_store"))
                    && (cache.glc || self.resource_barrier_memory & MEM_SEM_IMAGE_MEMORY != 0);
                let r = self.lower_image(
                    inst, name, *data, addr, *rsrc, *sampler, *dmask, *dim, *unorm, *r128, *a16, *d16,
                    *tfe, *lwe,
                );
                self.coherent = false;
                r
            }
            (
                Encoding::Flat | Encoding::Global | Encoding::Scratch,
                Fields::Flat {
                    dst,
                    addr,
                    data,
                    saddr,
                    offset,
                    lds,
                    cache,
                },
            ) => {
                self.coherent = cache.glc
                    || (self.resource_barrier_memory & MEM_SEM_UNIFORM_MEMORY != 0
                        && (name.starts_with("global_load_")
                            || name.starts_with("global_store_")
                            || name.starts_with("flat_load_")
                            || name.starts_with("flat_store_")));
                let r = self.lower_flat(inst, name, *dst, *addr, *data, *saddr, *offset, *lds);
                self.coherent = false;
                r
            }
            (Encoding::Exp, Fields::Exp { target, src, .. }) if self.harness.is_some() => {
                self.harness_export(*target, *src);
                Ok(())
            }
            (
                Encoding::Exp,
                Fields::Exp {
                    target,
                    src,
                    compr,
                    done,
                    ..
                },
            ) => self.lower_exp(inst, *target, *src, *compr, *done),
            _ => Err(SpirvError::UnsupportedOpcode {
                offset: inst.offset,
                opcode: name.to_string(),
            }),
        }
    }

    pub(crate) fn init_mesh_outputs_uniform(&mut self) {
        if self.opts.stage != ShaderStage::Mesh
            || self.ngg()
            || self.mesh_outputs_set
            || self.harness.is_some()
        {
            return;
        }
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let c0 = self.b.const_u32(0);
        if self.mesh_fallback.is_some() {
            self.mesh_outputs_set = true;
            self.mesh_fallback_init_prims();
            return;
        }
        let max_v_n = self.opts.mesh_max_vertices.clamp(1, 256);
        let max_p_n = self.opts.mesh_max_primitives.clamp(1, 256);
        let max_v = self.b.const_u32(max_v_n);
        let max_p = self.b.const_u32(max_p_n);
        self.b.emit(OP_SET_MESH_OUTPUTS_EXT, &[max_v, max_p]);
        self.mesh_outputs_set = true;
        self.mesh_vertex_block();
        let (indices, cull) = self.mesh_prim_vars();
        let elem = self.mesh_prim_index_type();
        let zero_elem = self.b.const_null(elem);
        let elem_ptr = self.b.ty_ptr(SC_OUTPUT, elem);
        let bool_ptr = self.b.ty_ptr(SC_OUTPUT, bool_ty);
        let yes = self.b.const_bool(true);
        let idx_var = self.b.local_var_init(u32_ty, c0);
        let lid_init = self.load_local_invocation_index();
        self.b.store(idx_var, lid_init);
        let wg_threads = self
            .opts
            .workgroup_size[0]
            .max(1)
            .saturating_mul(self.opts.workgroup_size[1].max(1))
            .saturating_mul(self.opts.workgroup_size[2].max(1));
        let step_t = self.b.const_u32(wg_threads.max(1));
        let i_hdr = self.b.alloc_id();
        let i_body = self.b.alloc_id();
        let i_cont = self.b.alloc_id();
        let i_merge = self.b.alloc_id();
        self.b.branch(i_hdr);
        self.b.label(i_hdr);
        let cur_i = self.b.load(u32_ty, idx_var);
        let in_b = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[cur_i, max_p]);
        self.b.loop_merge(i_merge, i_cont);
        self.b.branch_cond(in_b, i_body, i_merge);
        self.b.label(i_body);
        let p_idx = self.b.access_chain(elem_ptr, indices, &[cur_i]);
        self.b.store(p_idx, zero_elem);
        let p_cull = self.b.access_chain(bool_ptr, cull, &[cur_i]);
        self.b.store(p_cull, yes);
        self.b.branch(i_cont);
        self.b.label(i_cont);
        let next_i = self.b.emit_res(OP_I_ADD, u32_ty, &[cur_i, step_t]);
        self.b.store(idx_var, next_i);
        self.b.branch(i_hdr);
        self.b.label(i_merge);
        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sem = self
            .b
            .const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
        self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem]);
        self.invalidate_cache();
    }

    fn mesh_fallback_group_va(&mut self) -> u32 {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let group_bytes = self.mesh_fallback.as_ref().unwrap().group_bytes;
        let pc_var = self.b.push_constants_var();
        self.b.add_interface_var(pc_var);
        let pc_ptr = self.b.ty_ptr(SC_PUSH_CONSTANT, u32_ty);
        let c0 = self.b.const_u32(0);
        let i_lo = self.b.const_u32(super::MESH_OUT_CS_DWORD);
        let i_hi = self.b.const_u32(super::MESH_OUT_CS_DWORD + 1);
        let i_cap = self.b.const_u32(super::MESH_OUT_CS_DWORD + 2);
        let p_lo = self.b.access_chain(pc_ptr, pc_var, &[c0, i_lo]);
        let p_hi = self.b.access_chain(pc_ptr, pc_var, &[c0, i_hi]);
        let p_cap = self.b.access_chain(pc_ptr, pc_var, &[c0, i_cap]);
        let va_lo = self.b.load(u32_ty, p_lo);
        let va_hi = self.b.load(u32_ty, p_hi);
        let cap = self.b.load(u32_ty, p_cap);
        let base_va = self.pack_u64(va_lo, va_hi);
        let wg = self.load_workgroup_id();
        let nwg = self.num_workgroups();
        let gx = self.b.composite_extract(u32_ty, wg, 0);
        let gy = self.b.composite_extract(u32_ty, wg, 1);
        let gz = self.b.composite_extract(u32_ty, wg, 2);
        let nx = self.b.composite_extract(u32_ty, nwg, 0);
        let ny = self.b.composite_extract(u32_ty, nwg, 1);
        let z_ny = self.b.emit_res(OP_I_MUL, u32_ty, &[gz, ny]);
        let zy = self.b.emit_res(OP_I_ADD, u32_ty, &[z_ny, gy]);
        let zy_nx = self.b.emit_res(OP_I_MUL, u32_ty, &[zy, nx]);
        let gid = self.b.emit_res(OP_I_ADD, u32_ty, &[zy_nx, gx]);
        let in_cap = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[gid, cap]);
        let g = self.b.select(u32_ty, in_cap, gid, cap);
        let g64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[g]);
        let stride64 = self.b.const_u64(u64::from(group_bytes));
        let off = self.b.emit_res(OP_I_MUL, u64_ty, &[g64, stride64]);
        self.b.emit_res(OP_I_ADD, u64_ty, &[base_va, off])
    }

    fn mesh_fallback_init_prims(&mut self) {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let prims = self.mesh_fallback.as_ref().unwrap().max_p;
        let group_va = self.mesh_fallback_group_va();
        let lane = self.load_local_invocation_index();
        let c0 = self.b.const_u32(0);
        let max_p = self.b.const_u32(prims);
        let culled_word = self.b.const_u32(0x8000_0000);
        let c4_64 = self.b.const_u64(4);
        let idx_var = self.b.local_var_init(u32_ty, c0);
        self.b.store(idx_var, lane);
        let wg_threads = self.opts.workgroup_size.iter().map(|&n| n.max(1)).product::<u32>().max(1);
        let step_t = self.b.const_u32(wg_threads);
        let i_hdr = self.b.alloc_id();
        let i_body = self.b.alloc_id();
        let i_cont = self.b.alloc_id();
        let i_merge = self.b.alloc_id();
        self.b.branch(i_hdr);
        self.b.label(i_hdr);
        let cur = self.b.load(u32_ty, idx_var);
        let in_b = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[cur, max_p]);
        self.b.loop_merge(i_merge, i_cont);
        self.b.branch_cond(in_b, i_body, i_merge);
        self.b.label(i_body);
        let cur64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[cur]);
        let off = self.b.emit_res(OP_I_MUL, u64_ty, &[cur64, c4_64]);
        let addr = self.b.emit_res(OP_I_ADD, u64_ty, &[group_va, off]);
        let ptr = self.card_ptr(addr, u32_ty, 4);
        self.b.store_aligned(ptr, culled_word, 4);
        self.b.branch(i_cont);
        self.b.label(i_cont);
        let next = self.b.emit_res(OP_I_ADD, u32_ty, &[cur, step_t]);
        self.b.store(idx_var, next);
        self.b.branch(i_hdr);
        self.b.label(i_merge);
        let wg = self.b.const_u32(SCOPE_WORKGROUP);
        let sem = self.b.const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_UNIFORM_MEMORY);
        self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem]);
        self.invalidate_cache();
    }

    pub fn emit_mesh_set_outputs(&mut self) {
        if self.opts.stage != ShaderStage::Mesh
            || self.ngg()
            || self.mesh_fallback.is_some()
            || (self.opts.target.uniform_mesh_outputs && self.mesh_outputs_set)
            || self.harness.is_some()
        {
            return;
        }
        let m0 = self.read_sgpr(124);
        let u32_ty = self.b.ty_u32();
        let mask12 = self.b.const_u32(0xFFF);
        let verts = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[m0, mask12]);
        let c12 = self.b.const_u32(12);
        let shifted = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[m0, c12]);
        let prims = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[shifted, mask12]);
        let max_v = self.b.const_u32(self.opts.mesh_max_vertices.clamp(1, 256));
        let max_p = self.b.const_u32(self.opts.mesh_max_primitives.clamp(1, 256));
        let verts_c = self.b.glsl(u32_ty, GLSL_U_MIN, &[verts, max_v]);
        let prims_c = self.b.glsl(u32_ty, GLSL_U_MIN, &[prims, max_p]);
        self.b.emit(OP_SET_MESH_OUTPUTS_EXT, &[verts_c, prims_c]);
        self.mesh_outputs_set = true;
    }

    fn unpack_halves(&mut self, val: u32) -> (u32, u32) {
        self.b.add_capability(CAP_STORAGE_INPUT_OUTPUT_16);
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let f16_ty = self.b.ty_f16();
        let pair_ty = self.b.ty_vec(f16_ty, 2);
        let vec4_ty = self.b.ty_vec(f16_ty, 4);
        let mut lows = [0u32; 4];
        let mut highs = [0u32; 4];
        for c in 0..4 {
            let f = self.b.composite_extract(f32_ty, val, c as u32);
            let bits = self.b.bitcast(u32_ty, f);
            let pair = self.b.bitcast(pair_ty, bits);
            lows[c] = self.b.composite_extract(f16_ty, pair, 0);
            highs[c] = self.b.composite_extract(f16_ty, pair, 1);
        }
        (
            self.b.composite_construct(vec4_ty, &lows),
            self.b.composite_construct(vec4_ty, &highs),
        )
    }
    fn vs_store_output(&mut self, loc: u32, half: bool, val: u32) {
        let key = loc as u8;
        let var = if let Some(&v) = self.vs_param_outputs.get(&key) {
            v
        } else {
            let vec4_ty = self.output_vec4(half);
            let ptr_ty = self.b.ty_ptr(SC_OUTPUT, vec4_ty);
            let v = self.b.global_var(ptr_ty, SC_OUTPUT);
            self.b.decorate(v, DEC_LOCATION, &[loc]);
            self.b.add_interface_var(v);
            self.vs_param_outputs.insert(key, v);
            v
        };
        self.emit_guarded(|ctx| ctx.b.store(var, val));
    }


    pub(crate) fn scrub_nan_vec4_f32(&mut self, val: u32) -> u32 {
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let vec4_ty = self.b.ty_vec4_f32();
        let mask_abs = self.b.const_u32(0x7FFF_FFFF);
        let inf_bits = self.b.const_u32(0x7F80_0000);
        let sign_bit = self.b.const_u32(0x8000_0000);
        let c0_u = self.b.const_u32(0);
        let zero_f = self.b.const_f32(0.0);
        let max_pos = self.b.const_f32(64512.0);
        let max_neg = self.b.const_f32(-64512.0);
        let mut out = [zero_f; 4];
        for c in 0..4u32 {
            let f = self.b.composite_extract(f32_ty, val, c);
            let bits = self.b.bitcast(u32_ty, f);
            let abs = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, mask_abs]);
            let is_nan = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[abs, inf_bits]);
            let is_inf = self.b.emit_res(OP_I_EQUAL, bool_ty, &[abs, inf_bits]);
            let sgn = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, sign_bit]);
            let is_neg = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[sgn, c0_u]);
            let held = self.b.select(f32_ty, is_neg, max_neg, max_pos);
            let no_inf = self.b.select(f32_ty, is_inf, held, f);
            out[c as usize] = self.b.select(f32_ty, is_nan, zero_f, no_inf);
        }
        self.b.composite_construct(vec4_ty, &out)
    }


    pub(crate) fn clamp_hdr_vec4_f32(&mut self, val: u32) -> u32 {
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let vec4_ty = self.b.ty_vec4_f32();
        let mask_abs = self.b.const_u32(0x7FFF_FFFF);
        let inf_bits = self.b.const_u32(0x7F80_0000);
        let max_bits = self.b.const_u32(0x477C_0000); // 64512.0f32, max finite B10 of R11G11B10_FLOAT
        let sign_bit = self.b.const_u32(0x8000_0000);
        let c0_u = self.b.const_u32(0);
        let zero_f = self.b.const_f32(0.0);
        let max_pos = self.b.const_f32(64512.0);
        let max_neg = self.b.const_f32(-64512.0);
        let mut out = [zero_f; 4];
        for c in 0..4u32 {
            let f = self.b.composite_extract(f32_ty, val, c);
            let bits = self.b.bitcast(u32_ty, f);
            let abs = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, mask_abs]);
            let bad_op = if (self.opts.fwd_mask & 4) != 0 {
                OP_U_GREATER_THAN_EQUAL
            } else {
                OP_U_GREATER_THAN
            };
            let is_nan = self.b.emit_res(bad_op, bool_ty, &[abs, inf_bits]);
            let is_big = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[abs, max_bits]);
            let sgn = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, sign_bit]);
            let is_neg = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[sgn, c0_u]);
            let held = self.b.select(f32_ty, is_neg, max_neg, max_pos);
            let clamped = self.b.select(f32_ty, is_big, held, f);
            out[c as usize] = self.b.select(f32_ty, is_nan, zero_f, clamped);
        }
        self.b.composite_construct(vec4_ty, &out)
    }

    pub(crate) fn scrub_nan_image_store_d16_uvec2(&mut self, val: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let uvec2_ty = self.b.ty_uvec2();
        let c0 = self.b.const_u32(0);
        let c16 = self.b.const_u32(16);
        let mask_lo = self.b.const_u32(0xFFFF);
        let mask_abs = self.b.const_u32(0x7FFF);
        let inf_bits = self.b.const_u32(0x7C00);
        let sign_mask = self.b.const_u32(0x8000);
        let max_h = self.b.const_u32(0x7BFF);
        let mut out_words = [c0; 2];
        for w in 0..2u32 {
            let word = self.b.composite_extract(u32_ty, val, w);
            let h0 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[word, mask_lo]);
            let h1 = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[word, c16]);
            let mut scrubbed = [c0; 2];
            for (i, h) in [h0, h1].into_iter().enumerate() {
                let abs = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[h, mask_abs]);
                let is_nan = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[abs, inf_bits]);
                let is_inf = self.b.emit_res(OP_I_EQUAL, bool_ty, &[abs, inf_bits]);
                let sgn = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[h, sign_mask]);
                let held = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sgn, max_h]);
                let no_inf = self.b.select(u32_ty, is_inf, held, h);
                scrubbed[i] = self.b.select(u32_ty, is_nan, c0, no_inf);
            }
            let hi_shifted = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[scrubbed[1], c16]);
            out_words[w as usize] = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[scrubbed[0], hi_shifted]);
        }
        self.b.composite_construct(uvec2_ty, &out_words)
    }

    fn output_vec4(&mut self, half: bool) -> u32 {
        if half {
            let f16_ty = self.b.ty_f16();
            self.b.ty_vec(f16_ty, 4)
        } else {
            self.b.ty_vec4_f32()
        }
    }
    fn mesh_store_output(&mut self, loc: u32, per_primitive: bool, half: bool, val: u32) {
        if let Some(layout) = self.mesh_fallback.as_mut() {
            if loc >= layout.param_slots {
                return;
            }
            layout.record_output(loc, per_primitive, half);
            let max = if per_primitive { layout.max_p } else { layout.max_v };
            let params_off = layout.params_off;
            let slot_len = layout.slot_len;
            let u64_ty = self.b.ty_u64();
            let vec4_ty = self.b.ty_vec4_f32();
            let idx = self.mesh_lane(max);
            let val_f32 = if half {
                self.b.emit_res(OP_F_CONVERT, vec4_ty, &[val])
            } else {
                val
            };
            let group_va = self.mesh_fallback_group_va();
            let idx64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[idx]);
            let c16 = self.b.const_u64(16);
            let elem_off = self.b.emit_res(OP_I_MUL, u64_ty, &[idx64, c16]);
            let slot_base = self.b.const_u64(u64::from(params_off) + u64::from(loc) * u64::from(slot_len) * 16);
            let rel = self.b.emit_res(OP_I_ADD, u64_ty, &[slot_base, elem_off]);
            let addr = self.b.emit_res(OP_I_ADD, u64_ty, &[group_va, rel]);
            let ptr = self.card_ptr(addr, vec4_ty, 16);
            self.emit_guarded(|ctx| ctx.b.store_aligned(ptr, val_f32, 16));
            return;
        }
        let max = if per_primitive {
            self.opts.mesh_max_primitives.clamp(1, 256)
        } else {
            self.opts.mesh_max_vertices.clamp(1, 256)
        };
        let vec4_ty = self.output_vec4(half);
        let key = loc as u8;
        let var = if let Some(&v) = self.mesh_param_outputs.get(&key) {
            v
        } else {
            let arr_ty = self.b.ty_array(vec4_ty, max);
            let ptr_ty = self.b.ty_ptr(SC_OUTPUT, arr_ty);
            let v = self.b.global_var(ptr_ty, SC_OUTPUT);
            self.b.decorate(v, DEC_LOCATION, &[loc]);
            if per_primitive {
                self.b.decorate(v, DEC_PER_PRIMITIVE_EXT, &[]);
            }
            self.b.add_interface_var(v);
            self.mesh_param_outputs.insert(key, v);
            v
        };
        let idx = self.mesh_lane(max);
        if self.opts.target.native_lanes()
            && let Some(masks) = self.opts.pixel_reads.0
            && let Some(bit) = 1u64.checked_shl(loc)
            && masks.iter().any(|mask| mask & bit == 0)
        {
            let scalar = if half { self.b.ty_f16() } else { self.b.ty_f32() };
            let ptr_ty = self.b.ty_ptr(SC_OUTPUT, scalar);
            self.emit_guarded(|ctx| {
                for (component, mask) in masks.into_iter().enumerate() {
                    if mask & bit != 0 {
                        let c = ctx.b.const_u32(component as u32);
                        let ptr = ctx.b.access_chain(ptr_ty, var, &[idx, c]);
                        let value = ctx.b.composite_extract(scalar, val, component as u32);
                        ctx.b.store(ptr, value);
                    }
                }
            });
            return;
        }
        let ptr_ty = self.b.ty_ptr(SC_OUTPUT, vec4_ty);
        let ptr = self.b.access_chain(ptr_ty, var, &[idx]);
        self.emit_guarded(|ctx| ctx.b.store(ptr, val));
    }

    fn extract_exp_vec4(&mut self, src: [Option<Operand>; 4], compr: bool) -> u32 {
        let f32_ty = self.b.ty_f32();
        let vec2_ty = self.b.ty_vec2_f32();
        let vec4_ty = self.b.ty_vec4_f32();
        let zero_f = self.b.const_f32(0.0);

        if compr {
            let lo_u = src[0].or(src[1]).map(|o| self.read_op_u32(&o));
            let hi_u = src[2].or(src[3]).map(|o| self.read_op_u32(&o));
            let (x, y) = if let Some(u) = lo_u {
                let xy = self.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[u]);
                (
                    self.b.composite_extract(f32_ty, xy, 0),
                    self.b.composite_extract(f32_ty, xy, 1),
                )
            } else {
                (zero_f, zero_f)
            };
            let (z, w) = if let Some(u) = hi_u {
                let zw = self.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[u]);
                (
                    self.b.composite_extract(f32_ty, zw, 0),
                    self.b.composite_extract(f32_ty, zw, 1),
                )
            } else {
                (zero_f, zero_f)
            };
            self.b.composite_construct(vec4_ty, &[x, y, z, w])
        } else {
            let mut elems = [zero_f; 4];
            for (c, s) in src.iter().enumerate() {
                if let Some(op) = s {
                    let u = self.read_op_u32(op);
                    elems[c] = self.b.bitcast(f32_ty, u);
                }
            }
            self.b.composite_construct(vec4_ty, &elems)
        }
    }

    fn pixel_export(&mut self, src: [Option<Operand>; 4], compr: bool, nibble: u32, kind: u8) -> (u32, u32) {
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let f32_ty = self.b.ty_f32();
        let zero = self.b.const_u32(0);
        let mut raw = [zero; 4];
        if compr {
            let vec2_ty = self.b.ty_vec2_f32();
            for half in 0..2 {
                let Some(op) = src[2 * half].or(src[2 * half + 1]) else {
                    continue;
                };
                let word = self.read_op_u32(&op);
                let pair = match (kind, nibble) {
                    (0, _) => {
                        let f = match nibble {
                            5 => GLSL_UNPACK_UNORM_2X16,
                            6 => GLSL_UNPACK_SNORM_2X16,
                            _ => GLSL_UNPACK_HALF_2X16,
                        };
                        let v = self.b.glsl(vec2_ty, f, &[word]);
                        let a = self.b.composite_extract(f32_ty, v, 0);
                        let b = self.b.composite_extract(f32_ty, v, 1);
                        [self.b.bitcast(u32_ty, a), self.b.bitcast(u32_ty, b)]
                    }
                    _ => {
                        let c0 = self.b.const_u32(0);
                        let c16 = self.b.const_u32(16);
                        if nibble == 8 || kind == 2 {
                            let lo = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[word, c0, c16]);
                            let hi = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[word, c16, c16]);
                            [lo, hi]
                        } else {
                            let lo = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[word, c0, c16]);
                            let hi = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[word, c16, c16]);
                            [lo, hi]
                        }
                    }
                };
                raw[2 * half] = pair[0];
                raw[2 * half + 1] = pair[1];
            }
        } else {
            for (c, s) in src.iter().enumerate() {
                if let Some(op) = s {
                    raw[c] = self.read_op_u32(op);
                }
            }
        }
        match kind {
            1 => {
                let ty = self.b.ty_uvec4();
                (ty, self.b.composite_construct(ty, &raw))
            }
            2 => {
                let ty = self.b.ty_ivec4();
                let elems: Vec<u32> = raw.iter().map(|&r| self.b.bitcast(i32_ty, r)).collect();
                (ty, self.b.composite_construct(ty, &elems))
            }
            _ => {
                let ty = self.b.ty_vec4_f32();
                let elems: Vec<u32> = raw.iter().map(|&r| self.b.bitcast(f32_ty, r)).collect();
                (ty, self.b.composite_construct(ty, &elems))
            }
        }
    }

    fn lower_exp(
        &mut self,
        _inst: &Instruction,
        target: u8,
        src: [Option<Operand>; 4],
        compr: bool,
        done: bool,
    ) -> Result<(), SpirvError> {
        if self.opts.stage == ShaderStage::Pixel && done && self.cfg.modifies_exec {
            let active = self.exec_active();
            let bool_ty = self.b.ty_bool();
            let dead = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[active]);
            let demote_lbl = self.b.alloc_id();
            let cont_lbl = self.b.alloc_id();
            self.b.selection_merge(cont_lbl);
            self.b.branch_cond(dead, demote_lbl, cont_lbl);
            self.b.label(demote_lbl);
            self.b.add_capability(CAP_DEMOTE_TO_HELPER_INVOCATION);
            self.b.emit(OP_DEMOTE_TO_HELPER_INVOCATION, &[]);
            self.uses_demote = true;
            self.b.branch(cont_lbl);
            self.b.label(cont_lbl);
            self.invalidate_cache();
        }

        match (self.opts.stage, target) {
            (ShaderStage::Pixel, 0..=7) => {
                let dual = self.opts.ps_dual_source && target <= 1;
                let slot = if dual {
                    0
                } else if self.opts.ps_col_format != 0 && self.opts.ps_shader_mask != 0 {
                    export_slots(self.opts.ps_col_format, self.opts.ps_shader_mask)[target as usize]
                        .unwrap_or(target)
                } else {
                    target
                };
                let nibble = (self.opts.ps_col_format >> (4 * u32::from(target))) & 0xf;
                let kind = self.opts.ps_output_kinds[usize::from(slot & 7)];
                let (ty, raw_val) = self.pixel_export(src, compr, nibble, kind);
                let val = if (self.opts.fwd_mask & 8) != 0 {
                    self.b.const_null(ty)
                } else if kind == 0 && self.opts.target.emulate_mesh {
                    self.clamp_hdr_vec4_f32(raw_val)
                } else {
                    raw_val
                };
                let index = if dual { target } else { 0 };
                let var = if let Some(&v) = self.ps_color_outputs.get(&(slot, index)) {
                    v
                } else {
                    let ptr_ty = self.b.ty_ptr(SC_OUTPUT, ty);
                    let v = self.b.global_var(ptr_ty, SC_OUTPUT);
                    self.b.decorate(v, DEC_LOCATION, &[u32::from(slot)]);
                    if dual {
                        self.b.decorate(v, DEC_INDEX, &[u32::from(index)]);
                    }
                    self.b.add_interface_var(v);
                    self.ps_color_outputs.insert((slot, index), v);
                    v
                };
                self.emit_guarded(|ctx| ctx.b.store(var, val));
            }
            (ShaderStage::Pixel, 8) => {
                let f32_ty = self.b.ty_f32();
                let i32_ty = self.b.ty_i32();
                if let Some(op) = src[0] {
                    let z_u = self.read_op_u32(&op);
                    let z_f = self.b.bitcast(f32_ty, z_u);
                    let var = if let Some(v) = self.ps_depth_out {
                        v
                    } else {
                        self.b.add_execution_mode(EXEC_MODE_DEPTH_REPLACING, &[]);
                        let ptr_ty = self.b.ty_ptr(SC_OUTPUT, f32_ty);
                        let v = self.b.global_var(ptr_ty, SC_OUTPUT);
                        self.b.decorate(v, DEC_BUILTIN, &[BUILTIN_FRAG_DEPTH]);
                        self.b.add_interface_var(v);
                        self.ps_depth_out = Some(v);
                        v
                    };
                    self.emit_guarded(|ctx| ctx.b.store(var, z_f));
                }
                if let Some(op) = src[1] && self.opts.target.stencil_export {
                    let st_u = self.read_op_u32(&op);
                    let st_i = self.b.bitcast(i32_ty, st_u);
                    let var = if let Some(v) = self.ps_stencil_out {
                        v
                    } else {
                        self.b.add_capability(CAP_STENCIL_EXPORT_EXT);
                        self.b.add_extension("SPV_EXT_shader_stencil_export");
                        let ptr_ty = self.b.ty_ptr(SC_OUTPUT, i32_ty);
                        let v = self.b.global_var(ptr_ty, SC_OUTPUT);
                        self.b
                            .decorate(v, DEC_BUILTIN, &[BUILTIN_FRAG_STENCIL_REF_EXT]);
                        self.b.add_interface_var(v);
                        self.ps_stencil_out = Some(v);
                        v
                    };
                    self.emit_guarded(|ctx| ctx.b.store(var, st_i));
                }
                if let Some(op) = src[2] {
                    let sm_u = self.read_op_u32(&op);
                    let sm_i = self.b.bitcast(i32_ty, sm_u);
                    let var = if let Some(v) = self.ps_sample_mask_out {
                        v
                    } else {
                        let arr_ty = self.b.ty_array(i32_ty, 1);
                        let ptr_ty = self.b.ty_ptr(SC_OUTPUT, arr_ty);
                        let v = self.b.global_var(ptr_ty, SC_OUTPUT);
                        self.b.decorate(v, DEC_BUILTIN, &[BUILTIN_SAMPLE_MASK]);
                        self.b.add_interface_var(v);
                        self.ps_sample_mask_out = Some(v);
                        v
                    };
                    let ptr_ty = self.b.ty_ptr(SC_OUTPUT, i32_ty);
                    let c0 = self.b.const_u32(0);
                    let ptr = self.b.access_chain(ptr_ty, var, &[c0]);
                    self.emit_guarded(|ctx| ctx.b.store(ptr, sm_i));
                }
            }
            (_, 9) => {}
            (ShaderStage::Vertex | ShaderStage::Geometry | ShaderStage::Domain, 12) => {
                let val = self.extract_exp_vec4(src, compr);
                let var = if let Some(v) = self.vs_pos_out {
                    v
                } else {
                    let vec4_ty = self.b.ty_vec4_f32();
                    let ptr_ty = self.b.ty_ptr(SC_OUTPUT, vec4_ty);
                    let v = self.b.global_var(ptr_ty, SC_OUTPUT);
                    self.b.decorate(v, DEC_BUILTIN, &[BUILTIN_POSITION]);
                    self.b.add_interface_var(v);
                    self.vs_pos_out = Some(v);
                    v
                };
                self.emit_guarded(|ctx| ctx.b.store(var, val));
            }
            (ShaderStage::Vertex | ShaderStage::Geometry | ShaderStage::Domain, 13 | 14)
                if self.opts.vs_pos_format != 0 =>
            {
                let (clip, cull) = self.stage_distances()?.unwrap_or((0, 0));
                let f32_ty = self.b.ty_f32();
                let ptr_ty = self.b.ty_ptr(SC_OUTPUT, f32_ty);
                let first = if target == 13 { 0u32 } else { 4 };
                let mut stores = Vec::new();
                for (c, s) in src.iter().enumerate() {
                    let k = first + c as u32;
                    let Some(op) = s else { continue };
                    let (var, at) = if k < clip {
                        (self.vs_distance_var(false, clip), k)
                    } else if k < clip + cull {
                        (self.vs_distance_var(true, cull), k - clip)
                    } else {
                        continue;
                    };
                    let u = self.read_op_u32(op);
                    let f = self.b.bitcast(f32_ty, u);
                    let a = self.b.const_u32(at);
                    let ptr = self.b.access_chain(ptr_ty, var, &[a]);
                    stores.push((ptr, f));
                }
                self.emit_guarded(|ctx| {
                    for (ptr, f) in stores {
                        ctx.b.store(ptr, f);
                    }
                });
            }
            (ShaderStage::Vertex | ShaderStage::Geometry | ShaderStage::Domain, 13 | 14) => {
                let f32_ty = self.b.ty_f32();
                let var = if let Some(v) = self.vs_clip_out {
                    v
                } else {
                    self.b.add_capability(CAP_CLIP_DISTANCE);
                    let arr_ty = self.b.ty_array(f32_ty, 8);
                    let ptr_ty = self.b.ty_ptr(SC_OUTPUT, arr_ty);
                    let v = self.b.global_var(ptr_ty, SC_OUTPUT);
                    self.b.decorate(v, DEC_BUILTIN, &[BUILTIN_CLIP_DISTANCE]);
                    self.b.add_interface_var(v);
                    self.vs_clip_out = Some(v);
                    v
                };
                let base_idx = if target == 13 { 0u32 } else { 4u32 };
                let ptr_ty = self.b.ty_ptr(SC_OUTPUT, f32_ty);
                for (c, s) in src.iter().enumerate() {
                    if let Some(op) = s {
                        let u = self.read_op_u32(op);
                        let f = self.b.bitcast(f32_ty, u);
                        let idx_c = self.b.const_u32(base_idx + c as u32);
                        let ptr = self.b.access_chain(ptr_ty, var, &[idx_c]);
                        self.emit_guarded(|ctx| ctx.b.store(ptr, f));
                    }
                }
            }
            (ShaderStage::Vertex | ShaderStage::Geometry | ShaderStage::Domain | ShaderStage::Mesh, 32..=63) => {
                let places = param_places(self.opts, target - 32);
                if places.iter().any(|p| p.read) {
                    let val = self.extract_exp_vec4(src, compr);
                    let mut halves = None;
                    for place in places.into_iter().filter(|p| p.read) {
                        let stored = match place.half {
                            None => val,
                            Some(high) => {
                                let (lows, highs) = *halves.get_or_insert_with(|| self.unpack_halves(val));
                                if high { highs } else { lows }
                            }
                        };
                        if self.opts.stage == ShaderStage::Mesh {
                            self.mesh_store_output(place.location, place.per_primitive, place.half.is_some(), stored);
                        } else {
                            self.vs_store_output(place.location, place.half.is_some(), stored);
                        }
                    }
                }
            }
            (ShaderStage::Mesh, 12) => {
                let val = self.extract_exp_vec4(src, compr);
                if let Some(layout) = self.mesh_fallback.as_ref() {
                    let max_v = layout.max_v;
                    let pos_off = layout.pos_off;
                    let u64_ty = self.b.ty_u64();
                    let vec4_ty = self.b.ty_vec4_f32();
                    let idx = self.mesh_lane(max_v);
                    let group_va = self.mesh_fallback_group_va();
                    let idx64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[idx]);
                    let c16 = self.b.const_u64(16);
                    let elem_off = self.b.emit_res(OP_I_MUL, u64_ty, &[idx64, c16]);
                    let base = self.b.const_u64(u64::from(pos_off));
                    let rel = self.b.emit_res(OP_I_ADD, u64_ty, &[base, elem_off]);
                    let addr = self.b.emit_res(OP_I_ADD, u64_ty, &[group_va, rel]);
                    let ptr = self.card_ptr(addr, vec4_ty, 16);
                    self.emit_guarded(|ctx| ctx.b.store_aligned(ptr, val, 16));
                } else {
                let max_v = self.opts.mesh_max_vertices.clamp(1, 256);
                let var = self.mesh_vertex_block();
                let idx = self.mesh_lane(max_v);
                let c0 = self.b.const_u32(0);
                let vec4_ty = self.b.ty_vec4_f32();
                let ptr_ty = self.b.ty_ptr(SC_OUTPUT, vec4_ty);
                let ptr = self.b.access_chain(ptr_ty, var, &[idx, c0]);
                self.emit_guarded(|ctx| ctx.b.store(ptr, val));
                }
            }
            (ShaderStage::Mesh, 13 | 14) => {
                let (clip, cull) = self.mesh_distances();
                if clip + cull > 0 {
                    if let Some(layout) = self.mesh_fallback.as_ref() {
                        let max_v = layout.max_v;
                        let clip_off = layout.clip_off;
                        let cc_total = clip + cull;
                        let idx = self.mesh_lane(max_v);
                        let group_va = self.mesh_fallback_group_va();
                        let u64_ty = self.b.ty_u64();
                        let f32_ty = self.b.ty_f32();
                        let idx64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[idx]);
                        let stride64 = self.b.const_u64(u64::from(cc_total * 4));
                        let v_off = self.b.emit_res(OP_I_MUL, u64_ty, &[idx64, stride64]);
                        let base = self.b.const_u64(u64::from(clip_off));
                        let rel = self.b.emit_res(OP_I_ADD, u64_ty, &[base, v_off]);
                        let v_addr = self.b.emit_res(OP_I_ADD, u64_ty, &[group_va, rel]);
                        let first = if target == 13 { 0u32 } else { 4 };
                        let mut stores = Vec::new();
                        for (c, s) in src.iter().enumerate() {
                            let k = first + c as u32;
                            let Some(op) = s else { continue };
                            if k >= cc_total { continue; }
                            let u = self.read_op_u32(op);
                            let f = self.b.bitcast(f32_ty, u);
                            let koff = self.b.const_u64(u64::from(k * 4));
                            let addr = self.b.emit_res(OP_I_ADD, u64_ty, &[v_addr, koff]);
                            let ptr = self.card_ptr(addr, f32_ty, 4);
                            stores.push((ptr, f));
                        }
                        self.emit_guarded(|ctx| {
                            for (ptr, f) in stores {
                                ctx.b.store_aligned(ptr, f, 4);
                            }
                        });
                    } else {
                    let var = self.mesh_vertex_block();
                    let max_v = self.opts.mesh_max_vertices.clamp(1, 256);
                    let idx = self.mesh_lane(max_v);
                    let f32_ty = self.b.ty_f32();
                    let ptr_ty = self.b.ty_ptr(SC_OUTPUT, f32_ty);
                    let first = if target == 13 { 0u32 } else { 4 };
                    let mut stores = Vec::new();
                    for (c, s) in src.iter().enumerate() {
                        let k = first + c as u32;
                        let Some(op) = s else { continue };
                        let (member, at) = if k < clip {
                            (1, k)
                        } else if k < clip + cull {
                            (if clip > 0 { 2 } else { 1 }, k - clip)
                        } else {
                            continue;
                        };
                        let u = self.read_op_u32(op);
                        let f = self.b.bitcast(f32_ty, u);
                        let m = self.b.const_u32(member);
                        let a = self.b.const_u32(at);
                        let ptr = self.b.access_chain(ptr_ty, var, &[idx, m, a]);
                        stores.push((ptr, f));
                    }
                    self.emit_guarded(|ctx| {
                        for (ptr, f) in stores {
                            ctx.b.store(ptr, f);
                        }
                    });
                    }
                }
            }
            (ShaderStage::Mesh, 20) => {
                if let Some(op) = src[0] {
                    let prim_word = self.read_op_u32(&op);
                    if let Some(layout) = self.mesh_fallback.as_ref() {
                        let max_p = layout.max_p;
                        let u32_ty = self.b.ty_u32();
                        let u64_ty = self.b.ty_u64();
                        let idx = self.mesh_lane(max_p);
                        let group_va = self.mesh_fallback_group_va();
                        let idx64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[idx]);
                        let c4 = self.b.const_u64(4);
                        let off = self.b.emit_res(OP_I_MUL, u64_ty, &[idx64, c4]);
                        let addr = self.b.emit_res(OP_I_ADD, u64_ty, &[group_va, off]);
                        let ptr = self.card_ptr(addr, u32_ty, 4);
                        self.emit_guarded(|ctx| ctx.b.store_aligned(ptr, prim_word, 4));
                    } else {
                    let max_p = self.opts.mesh_max_primitives.clamp(1, 256);
                    let u32_ty = self.b.ty_u32();
                    let bool_ty = self.b.ty_bool();
                    let mask9 = self.b.const_u32(0x1FF);
                    let c10 = self.b.const_u32(10);
                    let c20 = self.b.const_u32(20);
                    let i0 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[prim_word, mask9]);
                    let s1 = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[prim_word, c10]);
                    let i1 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[s1, mask9]);
                    let s2 = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[prim_word, c20]);
                    let i2 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[s2, mask9]);
                    let idx = self.mesh_lane(max_p);
                    let (indices, cull) = self.mesh_prim_vars();
                    let elem = self.mesh_prim_index_type();
                    let value = match self.opts.mesh_topology {
                        MeshTopology::Triangles => self.b.composite_construct(elem, &[i0, i1, i2]),
                        MeshTopology::Lines => self.b.composite_construct(elem, &[i0, i1]),
                        MeshTopology::Points => i0,
                    };
                    let elem_ptr = self.b.ty_ptr(SC_OUTPUT, elem);
                    let at = self.b.access_chain(elem_ptr, indices, &[idx]);
                    let c31 = self.b.const_u32(31);
                    let cull_bit = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[prim_word, c31]);
                    let c0 = self.b.const_u32(0);
                    let is_culled = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[cull_bit, c0]);
                    let bool_ptr = self.b.ty_ptr(SC_OUTPUT, bool_ty);
                    let cull_at = self.b.access_chain(bool_ptr, cull, &[idx]);
                    self.emit_guarded(|ctx| {
                        ctx.b.store(at, value);
                        ctx.b.store(cull_at, is_culled);
                    });
                    }
                }
            }
            _ => {}
        }

        Ok(())
    }
}

struct ParamPlace {
    location: u32,
    per_primitive: bool,
    half: Option<bool>,
    read: bool,
}

fn pixel_link(opts: &ShaderOptions) -> Option<super::psin::Linked> {
    let producer = matches!(
        opts.stage,
        ShaderStage::Vertex | ShaderStage::Mesh | ShaderStage::Geometry | ShaderStage::Domain
    );
    (producer && super::psin::wants_link(&opts.ps_input_cntl, opts.ps_in_control, &opts.ps_input_splits))
        .then(|| super::psin::linked(&opts.ps_input_cntl, opts.ps_in_control, &opts.ps_input_splits))
}

fn param_places(opts: &ShaderOptions, param: u8) -> Vec<ParamPlace> {
    let link = pixel_link(opts);
    let whole = match &link {
        Some(l) if opts.stage == ShaderStage::Mesh => {
            let first_prim = (opts.vs_out_config >> 1 & 0x1f) as u8 + 1;
            let prim_exports = opts.vs_out_config >> 8 & 0x1f;
            if prim_exports > 0 && param >= first_prim {
                let k = u32::from(param - first_prim);
                (k < prim_exports.min(l.prims)).then_some((l.prim_at + k, true))
            } else {
                (u32::from(param) < l.prim_at).then_some((u32::from(param), false))
            }
        }
        Some(l) => (u32::from(param) < l.prim_at).then_some((u32::from(param), false)),
        None => Some((u32::from(param), false)),
    };
    let Some((location, per_primitive)) = whole else {
        return Vec::new();
    };
    let mut places = vec![(location, per_primitive, None)];
    if let Some(l) = link.as_ref().filter(|_| !per_primitive) {
        if let Some(&[lo, hi]) = l.halves.get(&param) {
            places.extend([(lo, false, Some(false)), (hi, false, Some(true))]);
        }
        places.extend(l.splits.iter().filter(|((p, _), _)| *p == param).map(|(_, &loc)| (loc, false, None)));
        for [lo, hi] in l.half_splits.iter().filter(|((p, _), _)| *p == param).map(|(_, locs)| locs) {
            places.extend([(*lo, false, Some(false)), (*hi, false, Some(true))]);
        }
    }
    places
        .into_iter()
        .map(|(location, per_primitive, half)| ParamPlace {
            location,
            per_primitive,
            half,
            read: opts.pixel_reads.0.is_none_or(|reads| reads.iter().any(|mask| mask.checked_shr(location).is_none_or(|bits| bits & 1 != 0))),
        })
        .collect()
}

pub(crate) fn written_locations(code: &[u8], opts: &ShaderOptions) -> Option<[u64; 4]> {
    let cfg = Cfg::build(code, opts.wave64, opts.vgprs).ok()?;
    let mut mask = 0u64;
    for inst in cfg.blocks.iter().flat_map(|b| &b.insts) {
        if inst.encoding != Encoding::Exp {
            continue;
        }
        if let Fields::Exp { target: target @ 32..=63, .. } = inst.fields(opts.wave64) {
            for place in param_places(opts, target - 32) {
                mask |= 1u64.checked_shl(place.location)?;
            }
        }
    }
    Some([mask; 4])
}

#[cfg(test)]
mod tests {
    use crate::spirv::cfg::{BasicBlock, Cfg, Terminator};
    use crate::spirv::ops::MEM_SEM_UNIFORM_MEMORY;
    use crate::spirv::{ShaderOptions, ShaderStage};

    fn cfg_with(words: &[u32], uses_lds: bool) -> Cfg {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&bytes).expect("decodes");
        Cfg {
            blocks: vec![BasicBlock {
                id: 0,
                offset: 0,
                insts,
                term: Terminator::End,
            }],
            offset_to_block: std::collections::HashMap::new(),
            modifies_exec: false,
            uses_dynamic_vgprs: false,
            uses_lds,
            uses_scratch: false,
            max_vgpr: 0,
            max_sgpr: 0,
            read_sgprs: [false; 128],
            read_vgprs: [false; 256],
            live_in_sgprs: [false; 106],
        }
    }

    #[test]
    fn lds_compute_barrier_keeps_uav_memory_semantics_when_wave_fminmax_enabled() {
        // buffer_store_dword, ds_write_b32 (LDS), s_barrier, buffer_load_dword: the buffer
        // exchange across the barrier must keep its uniform-memory semantics with LDS in use.
        let words: [u32; 8] = [
            0xE070_2000, 0x8001_0201, 0xD834_0000, 0x0000_0203, 0xBF8A_0000, 0xE030_2000,
            0x8001_0000, 0xBF81_0000,
        ];
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: true,
            ..ShaderOptions::default()
        };
        let lds = cfg_with(&words, true);
        assert_eq!(
            super::resource_barrier_memory_gated(&lds, &opts, [128, 1, 1], true),
            MEM_SEM_UNIFORM_MEMORY
        );
        // Legacy (`PENGVIN_WAVE_FMINMAX=0`): the LDS drop returned no barrier memory at all.
        assert_eq!(
            super::resource_barrier_memory_gated(&lds, &opts, [128, 1, 1], false),
            0
        );
        // A single wave64 still needs no cross-wave device scope.
        assert_eq!(
            super::resource_barrier_memory_gated(&lds, &opts, [64, 1, 1], true),
            0
        );
        // The no-LDS path is unchanged in both modes.
        let no_lds = cfg_with(&words, false);
        for enabled in [false, true] {
            assert_eq!(
                super::resource_barrier_memory_gated(&no_lds, &opts, [128, 1, 1], enabled),
                MEM_SEM_UNIFORM_MEMORY
            );
        }
    }
}
