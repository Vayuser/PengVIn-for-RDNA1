mod builder;
pub mod merged;
mod cfg;
pub use cfg::BarrierPaths;
mod addresses;
mod check;
mod dead_code;
mod dead_stores;
mod exact;
mod execflow;
mod float_mode;
mod fp_clean;
pub use float_mode::{FloatModeRoute, unsupported_float_mode};
mod harness;
mod image;
mod image_indexed;
pub mod indexed_abi;
mod lower;
mod mem;
pub mod mesh_fallback;
use mem::CARD_CHECK_SCALAR_LOAD;
pub use mem::{
    CARD_CHECK_HEAD, CARD_CHECK_KEPT, CARD_CHECK_KINDS, CARD_CHECK_RECORD, CARD_FORMATS_GFX12,
    card_format_candidates, gfx11_buffer_format,
};
pub mod op_tally;
pub(crate) mod ops;
mod pcrel;
mod psin;
pub mod rayq;
mod rayquery;
pub use rayquery::{RayRegs, RayWalk, rayquery_walks};
pub use ray_nodes::{RAY_DIAG_BLOCK, RAY_DIAG_BLOCKS, ray_diag_site_block};
mod ray_nodes;
mod reduce;
pub mod rect_gs;
mod rounding;
mod rt_census;
pub use rt_census::{Lift, ProgramCensus, Site, Totals, Verdict, rt_census};
pub use rounding::{HalfRounding, follows as follows_half_rounding, rounds_by_mode};
mod salu;
mod shape;
pub use shape::{SpirvShape, spirv_shape};
mod table_cbv;
pub use table_cbv::table_cbv_resources;
mod target;
pub use target::{Addresses, DenormIndependence, Descriptors, LdsLimits, RayNodes, Target, TopLevel, Wave64};
mod buffer_modes;
pub use buffer_modes::census as buffer_modes_census;
mod task;
#[cfg(test)]
mod tests;
mod turns;
mod valu;
pub(crate) use turns::turns_fixed;
pub(crate) mod wave64;

use crate::ShaderError;
use crate::native::{HwStage, NativeProgram, StageIo};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    Compute,
    Vertex,
    Pixel,
    Mesh,
    Amplification,
    Geometry,
    Hull,
    Domain,
}

impl From<HwStage> for ShaderStage {
    fn from(s: HwStage) -> Self {
        match s {
            HwStage::Cs => ShaderStage::Compute,
            HwStage::Vs | HwStage::Ls | HwStage::Es => ShaderStage::Vertex,
            HwStage::Ps => ShaderStage::Pixel,
            HwStage::Ms => ShaderStage::Mesh,
            HwStage::As => ShaderStage::Amplification,
            HwStage::Gs => ShaderStage::Geometry,
            HwStage::Hs => ShaderStage::Hull,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MeshTopology {
    Points,
    Lines,
    #[default]
    Triangles,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HostGfx {
    #[default]
    Gfx10_3,
    Gfx11,
    Gfx12,
}

impl HostGfx {
    pub fn from_version(version: u32) -> Option<Self> {
        match version {
            0x0a03 => Some(Self::Gfx10_3),
            0x0b00 | 0x0b05 | 0x0b07 => Some(Self::Gfx11),
            0x0c00 => Some(Self::Gfx12),
            _ => None,
        }
    }

    pub fn title_tsharp(self, mut t: [u32; 8]) -> [u32; 8] {
        if self != Self::Gfx12 {
            return t;
        }
        let base = t[1] >> 25 & 31;
        let last = t[3] >> 15 & 31;
        let moved = t[3] >> 12 & 7 | (base >> 4) << 3 | (last >> 4) << 4;
        t[1] = t[1] & !(31 << 25) | moved << 25;
        t[3] = t[3] & !(0xff << 12) | (base & 15) << 12 | (last & 15) << 16;
        t
    }

    pub fn host_tsharp(self, mut t: [u32; 8]) -> [u32; 8] {
        if self != Self::Gfx12 {
            return t;
        }
        let moved = t[1] >> 25 & 31;
        let base = t[3] >> 12 & 15 | (moved >> 3 & 1) << 4;
        let last = t[3] >> 16 & 15 | (moved >> 4 & 1) << 4;
        t[1] = t[1] & !(31 << 25) | base << 25;
        t[3] = t[3] & !(0xff << 12) | (moved & 7) << 12 | last << 15;
        t
    }
}

pub const DISPATCH_THREADS: u32 = 32;

pub const QUAD_HIDDEN: u32 = 63;
pub const MESH_ROW_WORDS: std::ops::Range<usize> = 9..15;
pub const MESH_ROW_COUNT: u32 = 7;

pub const fn mesh_row(index: u32) -> std::ops::Range<usize> {
    let offset = 8 * index as usize;
    MESH_ROW_WORDS.start + offset..MESH_ROW_WORDS.end + offset
}

pub const MESH_ROW_PREFIX: std::ops::Range<usize> = mesh_row(1).end..mesh_row(1).end + 2;

const _: () = {
    assert!(mesh_row(1).start >= 17);
    assert!(MESH_ROW_PREFIX.end <= mesh_row(2).start);
    assert!(mesh_row(MESH_ROW_COUNT - 1).end <= QUAD_HIDDEN as usize);
};

/// The push-constant word that names which program of a merged compute program runs.
pub const VARIANT: u32 = 35;

/// The programs merged into one compute program: per console offset, the bit mask of the
/// programs an instruction belongs to. Unlisted instructions belong to all of them. Bit `n` is
/// the program that runs when push-constant word [`VARIANT`] holds `n`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Variants(pub std::sync::Arc<[(u32, u32)]>);

impl Variants {
    pub fn mask(&self, offset: usize) -> Option<u32> {
        let at = u32::try_from(offset).ok()?;
        self.0.binary_search_by_key(&at, |&(o, _)| o).ok().map(|k| self.0[k].1)
    }
}
pub const MESH_OUT_CS_DWORD: u32 = 60;
pub const MESH_OUT_VS_DWORD: u32 = 0;

pub const PROBE_REGS: usize = 12;
pub const PROBE_KEPT: u32 = 1 << 16;
pub const LIVE_PROBE_ADDRESS: u32 = 36;
pub const LIVE_PROBE_GROUPS: u32 = 65_532;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProbeReg {
    Scalar(u8),
    Vector(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProbeGroup {
    X(u32),
    Each([u32; 3]),
    LiveX,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ComputeProbe {
    pub ring: u64,
    pub after: u32,
    pub group: ProbeGroup,
    pub regs: [Option<ProbeReg>; PROBE_REGS],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Probe {
    Compute(ComputeProbe),
}

pub fn read_by_pixel(producer: &mut ShaderOptions, cntl: &[u32], in_control: u32, vs_out_config: u32, splits: &[(u8, u8)]) {
    if psin::wants_link(cntl, in_control, splits) {
        producer.ps_input_cntl = cntl.to_vec();
        producer.ps_in_control = in_control;
        producer.vs_out_config = vs_out_config;
        producer.ps_input_splits = splits.to_vec();
    }
}

pub fn pixel_link_wanted(cntl: &[u32], in_control: u32, splits: &[(u8, u8)]) -> bool {
    psin::wants_link(cntl, in_control, splits)
}

pub fn pixel_splits(code: &[u8], cntl: &[u32], in_control: u32, opts: &ShaderOptions) -> Vec<(u8, u8)> {
    psin::splits_wanted(cfg::Cfg::build(code, opts.wave64, 0), cntl, in_control, opts)
}

pub fn checked_pixel_splits(
    code: &[u8],
    cntl: &[u32],
    in_control: u32,
    opts: &ShaderOptions,
) -> Result<Vec<(u8, u8)>, crate::ShaderError> {
    let inputs = crate::native::checked_interpolation(code, cntl, in_control, opts.wave64)?;
    if !psin::may_split(&inputs, opts.ps_input_addr) {
        return Ok(Vec::new());
    }
    let cfg = cfg::Cfg::from_decoded(inputs.instructions, code.len(), opts.wave64, 0);
    Ok(psin::splits_wanted(cfg, cntl, in_control, opts))
}

pub fn pixel_reads(code: &[u8], opts: &ShaderOptions) -> Option<[u64; 4]> {
    psin::reads(code, opts).map(|(mask, _)| mask)
}

/// A location mask alone cannot distinguish flat reads from interpolated ones.
pub fn rect_interpolates_all(code: &[u8], opts: &ShaderOptions) -> bool {
    psin::reads(code, opts).is_some_and(|(_, interpolated_only)| interpolated_only)
}

pub fn written_outputs(code: &[u8], opts: &ShaderOptions) -> Option<[u64; 4]> {
    lower::written_locations(code, opts)
}

pub fn program_id(code: &[u8]) -> u32 {
    code.iter().fold(0x811c_9dc5u32, |h, &b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}
pub const AMPLIFICATION_TABLE: u32 = task::TABLE_DWORD;

#[derive(Debug, Clone, Copy, Default)]
pub struct HashedVertexExtents(pub bool);

impl std::hash::Hash for HashedVertexExtents {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        if self.0 {
            state.write(b"pengvin-ia-exact-byte-extents-v1");
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HashedPixelReads(pub Option<[u64; 4]>);

impl std::hash::Hash for HashedPixelReads {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        if let Some(reads) = self.0 {
            if reads == [reads[0]; 4] {
                state.write(b"pengvin-pixel-reads-v1");
                state.write(&reads[0].to_le_bytes());
            } else {
                state.write(b"pengvin-pixel-channels-v1");
                for mask in reads {
                    state.write(&mask.to_le_bytes());
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HashedTableCbvs(pub Vec<crate::native::UsedResource>);

impl std::ops::Deref for HashedTableCbvs {
    type Target = Vec<crate::native::UsedResource>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for HashedTableCbvs {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl From<Vec<crate::native::UsedResource>> for HashedTableCbvs {
    fn from(v: Vec<crate::native::UsedResource>) -> Self {
        Self(v)
    }
}

impl std::hash::Hash for HashedTableCbvs {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        if !self.0.is_empty() {
            state.write(b"pengvin-table-cbv-v1");
            self.0.hash(state);
        }
    }
}

#[derive(Debug, Clone)]
pub struct ShaderOptions {
    pub stage: ShaderStage,
    pub target: Target,
    pub wave64: bool,
    pub vgprs: u16,
    pub workgroup_size: [u32; 3],
    pub lds_bytes: u32,
    pub scratch_bytes: u32,
    pub user_sgpr_count: u8,
    pub user_sgpr_base: u32,
    pub ps_output_kinds: [u8; 8],
    pub compute_rsrc2: u32,
    pub ps_input_addr: u32,
    pub ps_in_control: u32,
    pub ps_input_cntl: Vec<u32>,
    pub ps_input_splits: Vec<(u8, u8)>,
    pub vs_out_config: u32,
    pub ps_col_format: u32,
    pub ps_shader_mask: u32,
    pub ps_z_format: u32,
    pub db_shader_control: u32,
    pub ps_baryc_cntl: u32,
    pub ps_per_sample: bool,
    /// The pipeline blends with a second source (D3D12 `SRC1_*` factors): export 1 is that source,
    /// declared at Location 0 Index 1 as Vulkan dual-source blending reads it, not at Location 1.
    pub ps_dual_source: bool,
    pub vs_clip_cntl: u32,
    pub vs_pos_format: u32,
    pub mesh_max_vertices: u32,
    pub mesh_max_primitives: u32,
    pub mesh_topology: MeshTopology,
    pub mesh_statistics: bool,
    pub mesh_rows: bool,
    pub ngg_es_verts: u32,
    pub payload_bytes: u32,
    pub dispatch_threads: bool,
    pub float_mode: u8,
    pub entry_point: String,
    pub strip_custom_ext_for_validation: bool,
    pub harness: Option<crate::harness::Mode>,
    pub probe: Option<Probe>,
    /// Console buffer formats (bit `n`: `GFX10_FORMAT` n) whose typed loads, then stores, the card does itself, by index alone on GFX12 or GFX11 with `gfx11_native_buffers`;
    /// 0: none, every such access is translated in full.
    pub card_formats: [u128; 2],
    /// Every buffer access translated in full on a GFX12 host too, none on the card's own buffer
    /// instructions (`native_buffers`): the reference the card tests hold those instructions to.
    pub full_buffers: bool,
    pub card_missed: Option<u64>,
    pub card_range: Option<(u32, u32)>,
    pub card_check: Option<u64>,
    pub card_check_program: u32,
    pub card_check_takes: bool,
    pub vertex_buffer_extents: HashedVertexExtents,
    pub table_cbvs: HashedTableCbvs,
    pub rq_null_tlas_counter: Option<u64>,
    pub variants: Option<Variants>,
    pub pixel_reads: HashedPixelReads,
    /// The runtime's counters of the lowered BVH walk (`PENGVIN_RAY_DIAG`), at one address in
    /// every process; a shader with them in it is another key, and meets no process without them.
    pub ray_diag_counter: Option<u64>,
    pub fwd_mask: u32,
    /// Run 12 A/B: `_lz` without explicit LOD lowers to implicit (op_kind 0).
    pub lz_normal: bool,
}

impl std::hash::Hash for ShaderOptions {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let Self {
            stage,
            variants,
            pixel_reads,
            target,
            wave64,
            vgprs,
            workgroup_size,
            lds_bytes,
            scratch_bytes,
            user_sgpr_count,
            user_sgpr_base,
            ps_output_kinds,
            compute_rsrc2,
            ps_input_addr,
            ps_in_control,
            ps_input_cntl,
            ps_input_splits,
            vs_out_config,
            ps_col_format,
            ps_shader_mask,
            ps_z_format,
            db_shader_control,
            ps_baryc_cntl,
            ps_per_sample,
            ps_dual_source,
            vs_clip_cntl,
            vs_pos_format,
            mesh_max_vertices,
            mesh_max_primitives,
            mesh_topology,
            mesh_statistics,
            mesh_rows,
            ngg_es_verts,
            payload_bytes,
            dispatch_threads,
            float_mode,
            entry_point,
            strip_custom_ext_for_validation,
            harness,
            probe,
            card_formats,
            full_buffers,
            card_missed,
            card_range,
            card_check,
            card_check_program,
            card_check_takes,
            vertex_buffer_extents,
            table_cbvs,
            rq_null_tlas_counter,
            ray_diag_counter,
            fwd_mask,
            lz_normal,
        } = self;
        lz_normal.hash(state);
        let Target {
            gfx,
            descriptors: _,
            addresses: _,
            wave64: _,
            ray_nodes: _,
            top_level: _,
            compute_derivative_groups,
            pack_half_not_rtz,
            native_mix_f16,
            rounds_halves_toward_zero,
            fragment_barycentric,
            gfx11_native_buffers,
            gfx11_mix_flushes_denormals,
            stencil_export: _,
            lds_limits: _,
            uniform_mesh_outputs: _,
            guarded_lane_shuffle: _,
            widen_rcp_f16: _,
            nvidia_shapes: _,
            turns: _,
            log2: _,
            flushes_f32_denormals: _,
            keeps_f32_denormals: _,
            denorm_independence: _,
            keeps_nan_payloads: _,
            split_utof: _,
            f2i_sat: _,
            quad_mask_word,
            emulate_mesh: _,
        } = target;
        std::hash::Hash::hash(stage, state);
        std::hash::Hash::hash(compute_derivative_groups, state);
        std::hash::Hash::hash(wave64, state);
        std::hash::Hash::hash(vgprs, state);
        std::hash::Hash::hash(workgroup_size, state);
        std::hash::Hash::hash(lds_bytes, state);
        std::hash::Hash::hash(scratch_bytes, state);
        std::hash::Hash::hash(user_sgpr_count, state);
        std::hash::Hash::hash(user_sgpr_base, state);
        std::hash::Hash::hash(ps_output_kinds, state);
        std::hash::Hash::hash(compute_rsrc2, state);
        std::hash::Hash::hash(ps_input_addr, state);
        std::hash::Hash::hash(ps_in_control, state);
        std::hash::Hash::hash(ps_input_cntl, state);
        std::hash::Hash::hash(ps_input_splits, state);
        std::hash::Hash::hash(vs_out_config, state);
        std::hash::Hash::hash(ps_col_format, state);
        std::hash::Hash::hash(ps_shader_mask, state);
        std::hash::Hash::hash(ps_z_format, state);
        std::hash::Hash::hash(db_shader_control, state);
        // The slot of the quad-mask variant's flag (deleted by #1795 D35), so that every key on a host
        // that sets the mask on the card is the one its unmasked translation had.
        std::hash::Hash::hash(&false, state);
        std::hash::Hash::hash(ps_baryc_cntl, state);
        std::hash::Hash::hash(ps_per_sample, state);
        std::hash::Hash::hash(vs_clip_cntl, state);
        std::hash::Hash::hash(vs_pos_format, state);
        std::hash::Hash::hash(mesh_max_vertices, state);
        std::hash::Hash::hash(mesh_max_primitives, state);
        std::hash::Hash::hash(mesh_topology, state);
        if *mesh_rows {
            state.write(b"pengvin-mesh-grid-v2");
        }
        if *mesh_statistics {
            state.write(b"pengvin-mesh-statistics-v1");
        }
        std::hash::Hash::hash(ngg_es_verts, state);
        std::hash::Hash::hash(payload_bytes, state);
        std::hash::Hash::hash(dispatch_threads, state);
        std::hash::Hash::hash(gfx, state);
        std::hash::Hash::hash(pack_half_not_rtz, state);
        std::hash::Hash::hash(native_mix_f16, state);
        std::hash::Hash::hash(float_mode, state);
        std::hash::Hash::hash(rounds_halves_toward_zero, state);
        std::hash::Hash::hash(fragment_barycentric, state);
        std::hash::Hash::hash(entry_point, state);
        std::hash::Hash::hash(strip_custom_ext_for_validation, state);
        std::hash::Hash::hash(harness, state);
        std::hash::Hash::hash(probe, state);
        std::hash::Hash::hash(card_formats, state);
        std::hash::Hash::hash(full_buffers, state);
        std::hash::Hash::hash(gfx11_native_buffers, state);
        std::hash::Hash::hash(gfx11_mix_flushes_denormals, state);
        std::hash::Hash::hash(card_missed, state);
        std::hash::Hash::hash(card_range, state);
        std::hash::Hash::hash(card_check, state);
        std::hash::Hash::hash(card_check_program, state);
        std::hash::Hash::hash(card_check_takes, state);
        std::hash::Hash::hash(vertex_buffer_extents, state);
        std::hash::Hash::hash(table_cbvs, state);
        std::hash::Hash::hash(pixel_reads, state);
        if let Some(v) = variants {
            state.write(b"pengvin-variants-v1");
            std::hash::Hash::hash(&format!("{v:?}"), state);
        }
        target.hash_seams(state);
        target.hash_extra_facts(state);
        target.hash_nvidia_shapes(state);
        target.hash_top_level(state);
        target.hash_f2i_sat(state);
        if *quad_mask_word && *stage == ShaderStage::Pixel {
            state.write(b"pengvin-quad-mask-word-v1");
        }
        target.hash_emulate_mesh(state);
        if let Some(va) = rq_null_tlas_counter {
            state.write(b"pengvin-rq-null-tlas-v1");
            std::hash::Hash::hash(va, state);
        }
        if let Some(va) = ray_diag_counter {
            state.write(b"pengvin-ray-diag-v2");
            std::hash::Hash::hash(va, state);
        }
        if *fwd_mask != 0 {
            state.write(b"pengvin-fwd-diag-v1");
            std::hash::Hash::hash(fwd_mask, state);
        }
    }
}

impl Default for ShaderOptions {
    fn default() -> Self {
        Self {
            stage: ShaderStage::Compute,
            target: Target::default(),
            wave64: true,
            vgprs: 0,
            workgroup_size: [64, 1, 1],
            lds_bytes: 0,
            scratch_bytes: 0,
            user_sgpr_count: 16,
            user_sgpr_base: 0,
            vertex_buffer_extents: HashedVertexExtents(false),
            ps_output_kinds: [0; 8],
            compute_rsrc2: 0,
            ps_input_addr: 0,
            ps_in_control: 0,
            ps_input_cntl: Vec::new(),
            ps_input_splits: Vec::new(),
            vs_out_config: 0,
            ps_col_format: 0,
            ps_shader_mask: 0,
            ps_z_format: 0,
            db_shader_control: 0,
            ps_baryc_cntl: 0,
            ps_per_sample: false,
            ps_dual_source: false,
            vs_clip_cntl: 0,
            vs_pos_format: 0,
            mesh_max_vertices: 256,
            mesh_max_primitives: 256,
            mesh_topology: MeshTopology::Triangles,
            mesh_statistics: false,
            mesh_rows: false,
            ngg_es_verts: 0,
            payload_bytes: 0,
            dispatch_threads: false,
            float_mode: crate::native::FLOAT_MODE,
            entry_point: "main".to_string(),
            strip_custom_ext_for_validation: false,
            harness: None,
            probe: None,
            card_formats: [0; 2],
            full_buffers: false,
            card_missed: None,
            card_range: None,
            card_check: None,
            card_check_program: 0,
            card_check_takes: false,
            table_cbvs: HashedTableCbvs::default(),
            rq_null_tlas_counter: None,
            variants: None,
            pixel_reads: HashedPixelReads::default(),
            ray_diag_counter: None,
            fwd_mask: 0,
            lz_normal: false,
        }
    }
}

impl ShaderOptions {
    pub fn from_native(prog: &NativeProgram) -> Self {
        let mut opts = Self {
            stage: ShaderStage::from(prog.stage),
            wave64: prog.wave64,
            vgprs: prog.vgprs,
            float_mode: prog.float_mode,
            ..Self::default()
        };
        match &prog.io {
            StageIo::Cs(cs) => {
                opts.workgroup_size = [
                    cs.threads[0].max(1),
                    cs.threads[1].max(1),
                    cs.threads[2].max(1),
                ];
                opts.compute_rsrc2 = cs.rsrc2;
                opts.lds_bytes = cs.lds_bytes();
                opts.user_sgpr_count = cs.user_sgprs();
            }
            StageIo::Ps {
                input_addr,
                db_shader_control,
                per_sample,
                formats,
                ..
            } => {
                opts.ps_input_addr = *input_addr;
                opts.db_shader_control = *db_shader_control;
                opts.ps_per_sample = *per_sample;
                if let Some(f) = formats {
                    opts.ps_col_format = f.col;
                    opts.ps_z_format = f.z;
                }
            }
            StageIo::Ms(ms) => {
                opts.workgroup_size = [ms.threads.max(1), 1, 1];
                opts.lds_bytes = ms.lds_bytes;
                opts.mesh_max_vertices = ms.max_vertices.clamp(1, 256);
                opts.mesh_max_primitives = ms.max_primitives.clamp(1, 256);
                opts.mesh_topology = match ms.topology {
                    1 => MeshTopology::Lines,
                    _ => MeshTopology::Triangles,
                };
                opts.vs_clip_cntl = ms.clip_cntl;
            }
            StageIo::As(io) => {
                opts.workgroup_size = [
                    io.cs.threads[0].max(1),
                    io.cs.threads[1].max(1),
                    io.cs.threads[2].max(1),
                ];
                opts.compute_rsrc2 = io.cs.rsrc2;
                opts.lds_bytes = io.cs.lds_bytes();
                opts.user_sgpr_count = io.cs.user_sgprs();
                opts.payload_bytes = io.payload_bytes;
            }
            StageIo::Vs { .. } | StageIo::None => {}
        }
        opts
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiteralSamplerSlot {
    pub ssharp: [u32; 4],
    pub compare: bool,
    pub word_offset: usize,
}

#[derive(Debug, Clone)]
pub struct CompiledShader {
    pub stage: ShaderStage,
    pub words: Vec<u32>,
    pub entry_point: String,
    pub workgroup_size: [u32; 3],
    pub lds_dwords: u32,
    pub uses_raw_desc: bool,
    pub uses_bvh64: bool,
    pub uses_demote: bool,
    pub wave64: bool,
    pub harness_points: Vec<(u32, u32)>,
    pub literal_samplers: Vec<LiteralSamplerSlot>,
    pub mesh_fallback: Option<mesh_fallback::MeshFallbackLayout>,
}

impl CompiledShader {
    pub fn as_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.words.len() * 4);
        for &w in &self.words {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SpirvError {
    #[error(transparent)]
    Shader(#[from] ShaderError),
    #[error("unsupported GFX10 instruction at {offset:#x}: {opcode}")]
    UnsupportedOpcode { offset: usize, opcode: String },
    #[error("SPIR-V lowering error: {0}")]
    Lowering(String),
    #[error("GFX10 code at {offset:#x}: refused address: {reason}")]
    CodeAddress { offset: usize, reason: String },
}

fn compute_derivative_mode([linear, _]: [bool; 2], [x, y, z]: [u32; 3]) -> Option<(u32, u32)> {
    use ops::*;
    (linear && x * y * z % 4 == 0).then_some((
        CAP_COMPUTE_DERIVATIVE_GROUP_LINEAR_KHR,
        EXEC_MODE_DERIVATIVE_GROUP_LINEAR_KHR,
    ))
}

pub(crate) fn quad_derivatives(
    cfg: &cfg::Cfg,
    options: &ShaderOptions,
    local_size: [u32; 3],
) -> Option<(u32, u32)> {
    if options.stage != ShaderStage::Compute || options.harness.is_some() || !execflow::derives_from_quads(cfg) {
        return None;
    }
    compute_derivative_mode(options.target.compute_derivative_groups, local_size)
}

pub(crate) fn whole_waves(options: &ShaderOptions) -> Option<u32> {
    let lanes = if options.wave64 { 64 } else { 32 };
    let threads: u32 = options.workgroup_size.iter().map(|&t| t.max(1)).product();
    (options.stage == ShaderStage::Compute && options.harness.is_none() && !threads.is_multiple_of(lanes))
        .then(|| threads.div_ceil(lanes) * lanes)
}

pub(crate) fn flat_local_size(options: &ShaderOptions) -> Option<u32> {
    if let Some(lanes) = whole_waves(options) {
        return Some(lanes);
    }
    if options.stage == ShaderStage::Compute
        && options.harness.is_none()
        && options.target.wave64 == Wave64::Paired
    {
        let [x, y, z] = options.workgroup_size.map(|t| t.max(1));
        if y > 1 || z > 1 || !x.is_multiple_of(32) {
            let threads = x.saturating_mul(y).saturating_mul(z);
            return Some(threads.div_ceil(32) * 32);
        }
    }
    None
}

pub(crate) fn local_id_maxima(options: &ShaderOptions) -> [u32; 3] {
    let [x, y, z] = options.workgroup_size.map(|t| t.max(1));
    let z = flat_local_size(options).map_or(z - 1, |n| (n.max(1) - 1) / x.saturating_mul(y));
    [x - 1, y - 1, z]
}

pub(crate) fn every_lane_on_host(options: &ShaderOptions) -> bool {
    let lanes = if options.wave64 { 64 } else { 32 };
    let threads: u32 = options.workgroup_size.iter().map(|&t| t.max(1)).product();
    options.harness.is_none()
        && match options.stage {
            ShaderStage::Compute => true,
            ShaderStage::Mesh => threads.is_multiple_of(lanes),
            _ => false,
        }
}

pub fn mesh_grid_supported(code: &[u8], opts: &ShaderOptions) -> bool {
    if opts.stage != ShaderStage::Mesh || !opts.wave64 || opts.target.gfx != HostGfx::Gfx12
        || !opts.target.native_lanes() || opts.target.uniform_mesh_outputs || opts.target.nvidia_shapes
        || opts.mesh_statistics || opts.harness.is_some() || opts.probe.is_some()
        || opts.ngg_es_verts == 0 || opts.payload_bytes != 0 || opts.user_sgpr_base != 0
        || !(10..=17).contains(&opts.user_sgpr_count)
    {
        return false;
    }
    let Ok((cfg, _)) = lifted(code, opts) else { return false };
    if cfg.blocks.iter().flat_map(|b| &b.insts).any(|i| {
        i.name().is_none_or(|n| n.contains("store") || n.contains("atomic"))
            || matches!(i.fields(true), crate::gfx10::Fields::Ds { gds: true, .. })
    }) {
        return false;
    }
    let cfg::CfgPlan::Structured(cfg::Region::Seq(seq)) = cfg.plan() else { return false };
    matches!(task::mesh_plan(&cfg, &seq, opts).and_then(|p| p.counts), Some(exact::Counts::Exact(_)))
}

pub fn translate_gfx10_to_spirv(
    code: &[u8],
    options: &ShaderOptions,
) -> Result<CompiledShader, SpirvError> {
    if let Some(seam) = options.target.unported() {
        return Err(SpirvError::Lowering(format!("the target asks for {seam}, which is not ported yet")));
    }
    float_mode::refuse_start(code, options.float_mode)?;
    let (cfg, rq_plan) = lifted(code, options)?;
    let plan = task::analyze(&cfg, code, options)?;
    lower::lower_program(&cfg, options, &plan, &rq_plan)
}

fn lifted(code: &[u8], options: &ShaderOptions) -> Result<(cfg::Cfg, rayquery::Plan), SpirvError> {
    let mut cfg = cfg::Cfg::build(code, options.wave64, options.vgprs)?;
    if let Some(variants) = &options.variants {
        if options.wave64 || options.stage != ShaderStage::Compute {
            return Err(SpirvError::Lowering("merged programs are wave32 compute only".into()));
        }
        cfg.guard_variants(variants)?;
    }
    float_mode::refuse(code, &cfg)?;
    if options.target.wave64 == Wave64::Paired
        && options.wave64
        && options.harness.is_none()
        && matches!(options.stage, ShaderStage::Mesh | ShaderStage::Amplification)
    {
        let left_out = if options.stage == ShaderStage::Mesh {
            cfg.barriers_left_out()
        } else {
            std::collections::HashSet::new()
        };
        cfg.split_paired_w64_blocks(&left_out);
    }
    if (options.dispatch_threads && options.stage == ShaderStage::Compute) || whole_waves(options).is_some() {
        cfg.modifies_exec = true;
    }
    let rq_plan = if options.target.ray_nodes == RayNodes::Structures
        && options.stage == ShaderStage::Compute
        && options.harness.is_none()
    {
        let rq = rayquery::analyze(&cfg, options.wave64);
        if !rq.unrewritten_hit_loads.is_empty() {
            let first = &rq.unrewritten_hit_loads[0].2;
            return Err(SpirvError::Lowering(format!(
                "rayquery: {} unrewritten post-hit load(s) in {:08x} (first: {first})",
                rq.unrewritten_hit_loads.len(),
                program_id(code),
            )));
        }
        if rq.is_active() && options.variants.is_some() {
            return Err(SpirvError::Lowering("merged programs make no ray queries".into()));
        }
        if rq.is_active() {
            rq.apply_to_cfg(&mut cfg, options.wave64);
        }
        rq
    } else {
        rayquery::Plan::default()
    };
    Ok((cfg, rq_plan))
}

pub const fn tlas_title_va(d0: u32, d1: u32) -> u64 {
    ((d1 as u64 & 0xffff) << 32) | (d0 as u64 & !0xff)
}

pub type TlasWords = Result<[crate::gfx10::samplers::Value; 2], crate::gfx10::samplers::Why>;

pub fn lifted_tlas_words(code: &[u8], options: &ShaderOptions) -> Result<Vec<TlasWords>, SpirvError> {
    if options.target.unported().is_some() {
        return Ok(Vec::new());
    }
    let (_, plan) = lifted(code, options)?;
    let sites = plan.tlas_descriptors();
    if sites.is_empty() {
        return Ok(Vec::new());
    }
    let program = crate::gfx10::exec::Program::new(code, options.wave64).map_err(|e| SpirvError::Lowering(e.to_string()))?;
    let wanted: Vec<(usize, u8)> = sites.iter().flatten().flat_map(|&(at, d0)| [(at, d0), (at, d0 + 1)]).collect();
    let mut values = crate::gfx10::samplers::scalars_before(&program, &wanted).into_iter();
    Ok(sites
        .iter()
        .map(|site| {
            let not_sgprs = crate::gfx10::samplers::Why::from(crate::gfx10::samplers::Cause::NotFollowed("a descriptor not in SGPRs, or merged from more than one shift"));
            site.ok_or(not_sgprs)?;
            let (d0, d1) = (values.next().expect("two values a site"), values.next().expect("two values a site"));
            match d0.why().or_else(|| d1.why()) {
                Some(why) => Err(why),
                None => Ok([d0, d1]),
            }
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlasView {
    Table { root_parameter: u8, dword: u32 },
    Heap { root_parameter: u8, index: IndexSource },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexSource {
    Fixed { offset: u32 },
    RootConstant { root_parameter: u8, dword: u32 },
    TableBufferWord { root_parameter: u8, dword: u32, offset: Option<u32> },
    RootBufferWord { root_parameter: u8, offset: Option<u32> },
    PerLane,
    SystemSgpr(u8),
    Untraced(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Untraced {
    NoViewLoad,
    Address(crate::gfx10::samplers::Why),
    NotOneParameter,
    Root { sgpr: u8, root: Option<crate::native::RootType> },
    Misplaced { offset: u32 },
    MovesInTable { root_parameter: u8 },
}

fn root_param_of(layout: &[crate::native::RootParam], sgpr: u8) -> Option<&crate::native::RootParam> {
    layout.iter().find(|p| p.user_data <= sgpr && u32::from(sgpr) < u32::from(p.user_data) + p.sgprs)
}

pub fn lifted_tlas_views(
    code: &[u8],
    options: &ShaderOptions,
    layout: &[crate::native::RootParam],
) -> Result<Vec<Result<TlasView, Untraced>>, SpirvError> {
    use crate::native::RootType;
    use rayquery::IndexFrom;
    if options.target.unported().is_some() {
        return Ok(Vec::new());
    }
    let (_, plan) = lifted(code, options)?;
    let views = plan.tlas_views();
    if views.is_empty() {
        return Ok(Vec::new());
    }
    let mut loads: Vec<rayquery::ViewLoad> = Vec::new();
    for (view, terms) in views.iter().flatten() {
        loads.push(*view);
        for term in terms {
            if let IndexFrom::Word { descriptor: Ok(load), .. } = term {
                loads.push(*load);
            }
        }
    }
    let program = crate::gfx10::exec::Program::new(code, options.wave64).map_err(|e| SpirvError::Lowering(e.to_string()))?;
    let wanted: Vec<(usize, u8)> = loads
        .iter()
        .flat_map(|v| [(v.at, v.base), (v.at, v.base + 1), (v.at, v.soffset.unwrap_or(crate::gfx10::NULL))])
        .collect();
    let values = crate::gfx10::samplers::scalars_before(&program, &wanted);
    let place = |load: &rayquery::ViewLoad| -> Result<(u8, u32, bool), Untraced> {
        let k = loads.iter().position(|l| l == load).expect("every load placed");
        let [lo, hi, soffset] = [&values[3 * k], &values[3 * k + 1], &values[3 * k + 2]];
        if let Some(why) = lo.why().or_else(|| hi.why()) {
            return Err(Untraced::Address(why));
        }
        let (mut sgprs, k, mut other) = lo.terms();
        let (s, c, o) = soffset.terms();
        sgprs.extend(s);
        other |= o;
        let (&[sgpr], Some(0)) = (&sgprs[..], hi.as_const()) else {
            return Err(Untraced::NotOneParameter);
        };
        Ok((sgpr, k.wrapping_add(c).wrapping_add(load.imm as u32), other))
    };
    let index = |heap: u8, terms: &[IndexFrom], offset: u32| -> IndexSource {
        let terms: Vec<&IndexFrom> = terms.iter().filter(|&&t| t != IndexFrom::Start(heap)).collect();
        let [term] = terms[..] else {
            return if terms.is_empty() { IndexSource::Fixed { offset } } else { IndexSource::Untraced("several run-time terms") };
        };
        match *term {
            IndexFrom::Start(r) => match root_param_of(layout, r) {
                Some(p) if p.root == RootType::Constants => {
                    IndexSource::RootConstant { root_parameter: p.slot, dword: u32::from(r - p.user_data) }
                }
                Some(_) => IndexSource::Untraced("an SGPR of a root parameter that is no constant"),
                None => IndexSource::SystemSgpr(r),
            },
            IndexFrom::Lane => IndexSource::PerLane,
            IndexFrom::Word { descriptor: Err(r), offset } => match root_param_of(layout, r) {
                Some(p) if p.root == RootType::Descriptor => {
                    IndexSource::RootBufferWord { root_parameter: p.slot, offset: offset.map(|o| o as u32) }
                }
                _ => IndexSource::Untraced("a word read through start SGPRs that are no root descriptor"),
            },
            IndexFrom::Word { descriptor: Ok(load), offset } => match place(&load) {
                Ok((sgpr, at, false)) => match root_param_of(layout, sgpr) {
                    Some(p) if p.root == RootType::Table => IndexSource::TableBufferWord {
                        root_parameter: p.slot,
                        dword: at / 4,
                        offset: offset.map(|o| o as u32),
                    },
                    _ => IndexSource::Untraced("a word of a buffer whose descriptor is in no table"),
                },
                _ => IndexSource::Untraced("a word of a buffer whose descriptor is at no fixed place"),
            },
            IndexFrom::Other(why) => IndexSource::Untraced(why),
        }
    };
    Ok(views
        .iter()
        .map(|view| {
            let (view, terms) = view.as_ref().ok_or(Untraced::NoViewLoad)?;
            let (sgpr, offset, other) = place(view)?;
            let param = root_param_of(layout, sgpr);
            match param.map(|p| (p.root, p.slot)) {
                Some((RootType::ResourceHeap, slot)) => {
                    Ok(TlasView::Heap { root_parameter: slot, index: index(sgpr, terms, offset) })
                }
                Some((RootType::Table, slot)) if other => Err(Untraced::MovesInTable { root_parameter: slot }),
                Some((RootType::Table, _)) if offset % 32 != 0 => Err(Untraced::Misplaced { offset }),
                Some((RootType::Table, slot)) => Ok(TlasView::Table { root_parameter: slot, dword: offset / 4 }),
                _ => Err(Untraced::Root { sgpr, root: param.map(|p| p.root) }),
            }
        })
        .collect())
}

#[doc(hidden)]
pub use wave64::UniformW64Census;

#[doc(hidden)]
pub fn uniform_w64_census(
    code: &[u8],
    options: &ShaderOptions,
) -> (Result<CompiledShader, SpirvError>, UniformW64Census) {
    wave64::UNIFORM_W64_CENSUS.with(|c| *c.borrow_mut() = Some(UniformW64Census::default()));
    let out = translate_gfx10_to_spirv(code, options);
    let census = wave64::UNIFORM_W64_CENSUS
        .with(|c| c.borrow_mut().take())
        .unwrap_or_default();
    (out, census)
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct ControlFlowShape {
    pub plan: &'static str,
    pub blocks: usize,
    pub dispatch_entries: usize,
    pub back_edges: usize,
    pub calls: bool,
    pub indirect: bool,
    pub modifies_exec: bool,
}

#[doc(hidden)]
pub fn half_rounding(code: &[u8], wave64: bool, float_mode: u8) -> Result<HalfRounding, SpirvError> {
    Ok(rounding::of(&cfg::Cfg::build(code, wave64, 0)?, float_mode))
}

pub fn half_results(code: &[u8], wave64: bool, float_mode: u8) -> Result<Vec<(usize, &'static str, Option<u8>)>, SpirvError> {
    Ok(rounding::rounded(&cfg::Cfg::build(code, wave64, 0)?, float_mode))
}

pub fn control_flow_shape(code: &[u8], wave64: bool) -> Result<ControlFlowShape, SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    let mut back_edges = 0;
    let mut calls = false;
    let mut indirect = false;
    for b in &cfg.blocks {
        match b.term {
            cfg::Terminator::Jump(t) => back_edges += usize::from(t <= b.id),
            cfg::Terminator::Branch { taken, not_taken, .. } => {
                back_edges += usize::from(taken <= b.id) + usize::from(not_taken <= b.id && not_taken != taken);
            }
            cfg::Terminator::Call { .. } => calls = true,
            cfg::Terminator::IndirectJump { .. } => indirect = true,
            cfg::Terminator::End => {}
        }
    }
    let (plan, dispatch_entries) = match cfg.plan() {
        cfg::CfgPlan::SingleBlock => ("single", 0),
        cfg::CfgPlan::Structured(_) => ("structured", 0),
        cfg::CfgPlan::StateMachine => (
            cfg.structure().err().unwrap_or("state_machine"),
            cfg.plan_state_machine().entries.len(),
        ),
    };
    Ok(ControlFlowShape {
        plan,
        blocks: cfg.blocks.len(),
        dispatch_entries,
        back_edges,
        calls,
        indirect,
        modifies_exec: cfg.modifies_exec,
    })
}

#[doc(hidden)]
pub fn barrier_shape(code: &[u8], wave64: bool, stage: ShaderStage) -> Result<(BarrierPaths, BarrierPaths), SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    let console = cfg.barrier_paths(&std::collections::HashSet::new());
    let left_out = if stage == ShaderStage::Mesh { cfg.barriers_left_out() } else { Default::default() };
    Ok((console, cfg.barrier_paths(&left_out)))
}

#[doc(hidden)]
pub fn compute_group_splits(code: &[u8], wave64: bool, rsrc2: u32) -> Result<Vec<(usize, &'static str)>, SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    let user = ((rsrc2 >> 1) & 0x1F) as usize;
    let groups = (7..10).filter(|bit| rsrc2 >> bit & 1 != 0).count();
    let mut uniform = [false; 128];
    for c in uniform.iter_mut().take(user + groups) {
        *c = true;
    }
    Ok(cfg.group_splits(wave64, &uniform))
}

#[doc(hidden)]
pub fn region_reads(code: &[u8], wave64: bool, stage: ShaderStage, dispatch_threads: bool) -> Result<Vec<(usize, String, usize, String, u8)>, SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    let quads = stage == ShaderStage::Pixel || (stage == ShaderStage::Compute && execflow::derives_from_quads(&cfg));
    Ok(execflow::region_reads(&cfg, wave64, stage == ShaderStage::Pixel, quads, dispatch_threads && stage == ShaderStage::Compute))
}

#[doc(hidden)]
pub fn whole_wave_reductions(code: &[u8], wave64: bool) -> Result<Vec<usize>, SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    let mut at = Vec::new();
    for b in &cfg.blocks {
        for (i, act) in reduce::plan(&b.insts, wave64) {
            if matches!(act, reduce::Act::Capture { .. }) {
                at.push(b.insts[i].offset);
            }
        }
    }
    at.sort_unstable();
    Ok(at)
}

#[doc(hidden)]
pub fn tsharp_reads(code: &[u8], wave64: bool) -> Result<Vec<(usize, usize, u8, String)>, SpirvError> {
    use crate::gfx10::{Fields, Operand};
    use std::collections::{BTreeMap, BTreeSet};
    type Word = (usize, u8);
    #[derive(Clone, PartialEq)]
    struct Held {
        sgprs: Vec<BTreeSet<Word>>,
        lanes: BTreeMap<(u8, u8), BTreeSet<Word>>,
    }
    let lane = |op: &Operand| match *op {
        Operand::Const(c @ 128..=192) => Some(c - 128),
        Operand::Literal(v) if v < 64 => Some(v as u8),
        _ => None,
    };
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    let n = cfg.blocks.len();
    type Seen<'a> = dyn FnMut(Word, &Operand, &crate::gfx10::Instruction, bool) + 'a;
    let step = |held: &mut Held, inst: &crate::gfx10::Instruction, mut seen: Option<&mut Seen<'_>>| {
        let name = inst.name().unwrap_or("");
        let fields = inst.fields(wave64);
        if let Fields::Image { rsrc: rsrc @ Operand::Scalar { code, .. }, .. } = &fields {
            if let (Some(held), Some(f)) = (held.sgprs.get(*code as usize), seen.as_mut()) {
                for &w in held {
                    f(w, rsrc, inst, true);
                }
            }
            return;
        }
        if let Fields::Sop { dst: Some(Operand::Scalar { code: d, dwords }), src, .. } = &fields
            && matches!(name, "s_mov_b32" | "s_mov_b64")
            && let Some(Operand::Scalar { code: s, .. }) = src.first()
        {
            for k in 0..*dwords {
                let (d, s) = (d.saturating_add(k) as usize, s.saturating_add(k) as usize);
                if d < 128 {
                    held.sgprs[d] = held.sgprs.get(s).cloned().unwrap_or_default();
                }
            }
            return;
        }
        if let Fields::Valu(v) = &fields
            && name == "v_writelane_b32"
            && let (Some(Operand::Vector { reg, .. }), Some(Operand::Scalar { code, .. }), Some(at)) = (&v.dst, v.src.first(), v.src.get(1).and_then(lane))
        {
            match held.sgprs.get(*code as usize).filter(|w| !w.is_empty()).cloned() {
                Some(w) => held.lanes.insert((*reg, at), w),
                None => held.lanes.remove(&(*reg, at)),
            };
            return;
        }
        if let Fields::Valu(v) = &fields
            && name == "v_readlane_b32"
            && let (Some(Operand::Scalar { code, .. }), Some(Operand::Vector { reg, .. }), Some(at)) = (&v.dst, v.src.first(), v.src.get(1).and_then(lane))
            && (*code as usize) < 128
        {
            held.sgprs[*code as usize] = held.lanes.get(&(*reg, at)).cloned().unwrap_or_default();
            return;
        }
        let mut read = [false; 128];
        let mut written = [false; 128];
        cfg::collect_sgpr_rw(&fields, name, &mut read, &mut written);
        if let Some(f) = seen.as_mut()
            && !matches!(fields, Fields::Buffer { .. })
        {
            for c in 0..106 {
                if read[c] {
                    for &w in &held.sgprs[c] {
                        f(w, &Operand::Scalar { code: c as u8, dwords: 1 }, inst, false);
                    }
                }
            }
        }
        for c in 0..128 {
            if written[c] {
                held.sgprs[c].clear();
            }
        }
        if let Fields::Valu(v) = &fields
            && let Some(Operand::Vector { reg, dwords }) = &v.dst
        {
            let regs = *reg..reg.saturating_add(*dwords);
            held.lanes.retain(|(r, _), _| !regs.contains(r));
        }
        if let Fields::Smem { data: Some(Operand::Scalar { code, dwords }), .. } = &fields
            && (name.starts_with("s_load_dword") || name.starts_with("s_buffer_load_dword"))
        {
            for k in 0..*dwords {
                let c = code.saturating_add(k) as usize;
                if c < 106 {
                    held.sgprs[c] = BTreeSet::from([(inst.offset, k)]);
                }
            }
        }
    };
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for b in 0..n {
        for t in cfg.successors(b) {
            if t < n {
                preds[t].push(b);
            }
        }
    }
    let empty = Held { sgprs: vec![BTreeSet::new(); 128], lanes: BTreeMap::new() };
    let analyze = |tsharps: Option<&BTreeSet<usize>>| {
        let kept = |w: &BTreeSet<Word>| -> BTreeSet<Word> { w.iter().filter(|o| tsharps.is_none_or(|t| t.contains(&o.0))).copied().collect() };
        let into = |b: usize, outs: &[Option<Held>]| -> Held {
            let mut known = preds[b].iter().filter_map(|&p| outs[p].as_ref());
            let Some(first) = known.next().filter(|_| b != 0) else {
                return empty.clone();
            };
            let mut held = first.clone();
            for other in known {
                for (mine, theirs) in held.sgprs.iter_mut().zip(&other.sgprs) {
                    let (ours, others) = (kept(mine), kept(theirs));
                    *mine = if ours.is_empty() || others.is_empty() { BTreeSet::new() } else { &ours | &others };
                }
                held.lanes.retain(|k, w| match other.lanes.get(k) {
                    Some(theirs) => {
                        let (ours, others) = (kept(w), kept(theirs));
                        *w = &ours | &others;
                        !ours.is_empty() && !others.is_empty()
                    }
                    None => false,
                });
            }
            held
        };
        let mut outs: Vec<Option<Held>> = vec![None; n];
        let mut changed = true;
        let mut rounds = 0;
        while changed && rounds < 64 {
            changed = false;
            rounds += 1;
            for b in 0..n {
                let mut held = into(b, &outs);
                for inst in &cfg.blocks[b].insts {
                    step(&mut held, inst, None);
                }
                if outs[b].as_ref() != Some(&held) {
                    outs[b] = Some(held);
                    changed = true;
                }
            }
        }
        let mut starts: BTreeMap<usize, BTreeSet<(u8, u8)>> = BTreeMap::new();
        let mut candidates: Vec<(Word, usize, String)> = Vec::new();
        for (b, block) in cfg.blocks.iter().enumerate() {
            let mut held = into(b, &outs);
            for inst in &block.insts {
                step(
                    &mut held,
                    inst,
                    Some(&mut |(load, word): Word, op: &Operand, inst: &crate::gfx10::Instruction, image: bool| {
                        if image {
                            if let Operand::Scalar { dwords, .. } = op {
                                starts.entry(load).or_default().insert((word, *dwords));
                            }
                        } else {
                            candidates.push(((load, word), inst.offset, inst.text(wave64)));
                        }
                    }),
                );
            }
        }
        (starts, candidates)
    };
    let loads: BTreeSet<usize> = analyze(None).0.into_keys().collect();
    let (starts, candidates) = analyze(Some(&loads));
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for ((load, word), at, text) in candidates {
        if let Some(&(start, _)) = starts.get(&load).and_then(|s| s.iter().rev().find(|&&(s, n)| s <= word && word < s + n))
            && seen.insert((at, word - start))
        {
            found.push((load, at, word - start, text));
        }
    }
    found.sort();
    Ok(found)
}

pub fn live_in_sgprs(code: &[u8], wave64: bool) -> Result<Vec<u8>, SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    Ok((0..106u8).filter(|&s| cfg.live_in_sgprs[s as usize]).collect())
}
