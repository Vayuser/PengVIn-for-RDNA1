//! A native `Target` adds nothing to the translation key, so keys cached before this type stay valid.

use super::HostGfx;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Descriptors {
    Raw,
    Indexed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addresses {
    Identity,
    Rebased,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wave64 {
    Native,
    Paired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RayNodes {
    Native,
    Lowered,
    Structures,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DenormIndependence {
    Bits32Only,
    All,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopLevel {
    TitleAddress,
    /// In set 0's structure array (binding 65), in the row keyed by its title address (binding 64); needs indexed descriptors.
    Slot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LdsLimits {
    pub compute: u32,
    pub mesh: u32,
    pub task: u32,
}

impl LdsLimits {
    pub const DEFAULT: Self = Self {
        compute: 65_536,
        mesh: 28_672,
        task: 65_536,
    };

    pub const fn for_stage(self, stage: super::ShaderStage) -> u32 {
        match stage {
            super::ShaderStage::Mesh => self.mesh,
            super::ShaderStage::Amplification => self.task,
            _ => self.compute,
        }
    }
}

impl Default for LdsLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub gfx: HostGfx,
    pub descriptors: Descriptors,
    pub addresses: Addresses,
    pub wave64: Wave64,
    pub ray_nodes: RayNodes,
    pub top_level: TopLevel,
    pub compute_derivative_groups: [bool; 2],
    /// `PackHalf2x16` may not round toward zero (Vulkan leaves it to the driver; RADV's does), so results are corrected.
    pub pack_half_not_rtz: bool,
    pub native_mix_f16: bool,
    /// `shaderRoundingModeRTZFloat16`; without it an all-RTZ program is translated as mixed (host nearest, `v_cvt_f16_f32` RTZ itself).
    pub rounds_halves_toward_zero: bool,
    /// Linked half inputs fall back to packed per-vertex reads for local P2 rounding only with fragment shader barycentrics.
    pub fragment_barycentric: bool,
    /// GFX11 takes `native_buffers` and `card_formats` as GFX12 does, with STRIDE_SCALE and the compression bits given as 0.
    /// Set on GFX11.0 only: Mesa gives GFX11.5 (GFX1156) RESOURCE_LEVEL in word 3 bit 24, which that `V#` clears.
    pub gfx11_native_buffers: bool,
    /// GFX11's `v_fma_mix*` flush f32 denormal inputs themselves under DenormFlushToZero; set on GFX11.0 only, as GFX11.5/11.7 are untested.
    pub gfx11_mix_flushes_denormals: bool,
    pub stencil_export: bool,
    pub lds_limits: LdsLimits,
    pub uniform_mesh_outputs: bool,
    /// Guard `OpGroupNonUniformShuffle` with an active-lane ballot: an inactive source lane reads `SubgroupLocalInvocationId` and returns 0.
    pub guarded_lane_shuffle: bool,
    pub widen_rcp_f16: bool,
    /// NVIDIA's analyses that shrink the module: the dominator cache across diamonds, branchless lane regions and
    /// hoisted exports (#755 U14). Hashed only when set, as `f2i_sat` is.
    pub nvidia_shapes: bool,
    /// RADV's sine and cosine of turns (`RADV.alu`); without them the translation computes them itself (`turns.rs`).
    pub turns: bool,
    /// The host's `Log2` is the card's `v_log_f32`, as in RADV; without it the logarithm is computed in 64-bit floats.
    pub log2: bool,
    /// `shaderDenormFlushToZeroFloat32`; where it is missing or not settable for f32 alone, the translation flushes itself.
    pub flushes_f32_denormals: bool,
    pub keeps_f32_denormals: bool,
    /// `denormBehaviorIndependence`: f32 flushes while halves and doubles keep denormals, as the console does.
    pub denorm_independence: DenormIndependence,
    /// Float conversions and `OpFMul` keep a NaN's sign and payload (RADV); NVIDIA's give a canonical NaN and no Vulkan
    /// property says which, so without it NaN-carrying conversions and `omod` scaling are built from integer operations.
    pub keeps_nan_payloads: bool,
    /// Split `v_cvt_f32_u32` / `v_cvt_f64_u32` into 16-bit halves instead of one `OpConvertUToF(a)`.
    /// NVIDIA's SPIR-V compiler (620.85.02) miscompiles `OpBitFieldSExtract(u32)` (`v_bfe_i32`, SDWA `sext`,
    /// `s_sext_i32_i8/i16`) feeding `OpConvertUToF` into a signed conversion; RADV does not need this.
    pub split_utof: bool,
    /// RADV's saturating f32 to integer conversions (`RADV.alu`), defined for every source so no NIR pass folds them to poison.
    pub f2i_sat: bool,
    /// The card has no per-pixel sample mask a draw can set (patched RADV's `vkCmdSetQuadMaskPENGVIN` writes the
    /// console's `PA_SC_AA_MASK`), so every pixel stage demotes the pixels of its quad that push word `QUAD_HIDDEN` hides.
    pub quad_mask_word: bool,
    /// Emulate mesh shaders as compute + synthetic vertex shader on GPUs without `VK_EXT_mesh_shader`.
    pub emulate_mesh: bool,
}

impl Default for Target {
    fn default() -> Self {
        Self {
            gfx: HostGfx::Gfx10_3,
            descriptors: Descriptors::Raw,
            addresses: Addresses::Identity,
            wave64: Wave64::Native,
            ray_nodes: RayNodes::Native,
            top_level: TopLevel::TitleAddress,
            compute_derivative_groups: [false; 2],
            pack_half_not_rtz: false,
            native_mix_f16: false,
            rounds_halves_toward_zero: true,
            fragment_barycentric: true,
            gfx11_native_buffers: false,
            gfx11_mix_flushes_denormals: false,
            stencil_export: true,
            lds_limits: LdsLimits::DEFAULT,
            uniform_mesh_outputs: false,
            guarded_lane_shuffle: false,
            widen_rcp_f16: false,
            nvidia_shapes: false,
            turns: true,
            log2: true,
            flushes_f32_denormals: true,
            keeps_f32_denormals: true,
            denorm_independence: DenormIndependence::Bits32Only,
            keeps_nan_payloads: true,
            split_utof: false,
            f2i_sat: false,
            quad_mask_word: false,
            emulate_mesh: false,
        }
    }
}

impl Target {
    pub fn native(&self) -> bool {
        self.native_lanes() && self.ray_nodes == RayNodes::Native
    }

    pub fn native_lanes(&self) -> bool {
        self.descriptors == Descriptors::Raw
            && self.addresses == Addresses::Identity
            && self.wave64 == Wave64::Native
    }

    pub fn unported(&self) -> Option<&'static str> {
        if self.addresses == Addresses::Rebased && self.descriptors == Descriptors::Raw {
            // The card reads title addresses in its own descriptor words unrebased; the arena's base and size are in set 0, which only indexed descriptors declare.
            Some("rebased addresses with raw descriptors (#755 U10: rebased takes indexed descriptors)")
        } else if self.top_level == TopLevel::Slot && self.descriptors == Descriptors::Raw {
            // The structure table is set 0's bindings 64 and 65, which raw descriptors do not have.
            Some("structures bound by slot with raw descriptors (#1534 NV10b: slot takes indexed descriptors)")
        } else {
            None
        }
    }

    pub fn declares_f32_flush(&self) -> bool {
        self.flushes_f32_denormals && self.denorm_independence != DenormIndependence::None
    }

    pub(super) fn hash_seams<H: std::hash::Hasher>(&self, state: &mut H) {
        if self.native() {
            return;
        }
        state.write(b"pengvin-target-seams-v1");
        state.write(&[
            self.descriptors as u8,
            self.addresses as u8,
            self.wave64 as u8,
            self.ray_nodes as u8,
        ]);
    }

    /// Kept out of the extra facts, which are keyed whole and would change every key of a host with an extra fact set.
    pub(super) fn hash_top_level<H: std::hash::Hasher>(&self, state: &mut H) {
        if self.top_level == TopLevel::TitleAddress {
            return;
        }
        state.write(b"pengvin-target-top-level-v1");
        state.write(&[self.top_level as u8]);
    }

    pub(super) fn hash_f2i_sat<H: std::hash::Hasher>(&self, state: &mut H) {
        if self.f2i_sat {
            state.write(b"pengvin-target-f2i-sat-v1");
        }
    }

    pub(super) fn hash_emulate_mesh<H: std::hash::Hasher>(&self, state: &mut H) {
        if self.emulate_mesh {
            state.write(b"pengvin-target-emulate-mesh-v7-hdr");
        }
    }

    pub(super) fn hash_nvidia_shapes<H: std::hash::Hasher>(&self, state: &mut H) {
        if self.nvidia_shapes {
            state.write(b"pengvin-target-nvidia-shapes-v1");
        }
    }

    pub(super) fn default_extra_facts(&self) -> bool {
        self.stencil_export
            && self.lds_limits == LdsLimits::DEFAULT
            && !self.uniform_mesh_outputs
            && !self.guarded_lane_shuffle
            && !self.widen_rcp_f16
            && self.turns
            && self.log2
            && self.flushes_f32_denormals
            && self.denorm_independence == DenormIndependence::Bits32Only
            && self.keeps_nan_payloads
            && !self.split_utof
    }

    pub(super) fn hash_extra_facts<H: std::hash::Hasher>(&self, state: &mut H) {
        if self.default_extra_facts() {
            return;
        }
        state.write(b"pengvin-target-facts-v1");
        std::hash::Hash::hash(&self.stencil_export, state);
        std::hash::Hash::hash(&self.lds_limits, state);
        std::hash::Hash::hash(&self.uniform_mesh_outputs, state);
        std::hash::Hash::hash(&self.guarded_lane_shuffle, state);
        std::hash::Hash::hash(&self.widen_rcp_f16, state);
        // The slot of the retired deferred-store fact, still written as false so every cached key stays valid.
        std::hash::Hash::hash(&false, state);
        std::hash::Hash::hash(&self.turns, state);
        std::hash::Hash::hash(&self.log2, state);
        std::hash::Hash::hash(&self.flushes_f32_denormals, state);
        std::hash::Hash::hash(&self.denorm_independence, state);
        std::hash::Hash::hash(&self.keeps_nan_payloads, state);
        std::hash::Hash::hash(&self.split_utof, state);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::hash::{Hash, Hasher};

    use super::{Addresses, Descriptors, HostGfx, RayNodes, Target, TopLevel, Wave64};
    use crate::harness::Mode;
    use crate::native::{ResourceType, RootType, UsedResource};
    use crate::spirv::{
        ComputeProbe, HashedPixelReads, HashedTableCbvs, HashedVertexExtents, MeshTopology, PROBE_REGS, Probe, ProbeGroup, ProbeReg,
        ShaderOptions, ShaderStage,
    };

    #[derive(Default)]
    struct Bytes(Vec<u8>);

    impl Hasher for Bytes {
        fn finish(&self) -> u64 {
            0
        }
        fn write(&mut self, bytes: &[u8]) {
            self.0.extend_from_slice(bytes);
        }
    }

    fn bytes(value: &impl Hash) -> Vec<u8> {
        let mut out = Bytes::default();
        value.hash(&mut out);
        out.0
    }

    #[derive(Hash)]
    struct Legacy {
        stage: ShaderStage,
        compute_derivative_groups: [bool; 2],
        wave64: bool,
        vgprs: u16,
        workgroup_size: [u32; 3],
        lds_bytes: u32,
        scratch_bytes: u32,
        user_sgpr_count: u8,
        user_sgpr_base: u32,
        ps_output_kinds: [u8; 8],
        compute_rsrc2: u32,
        ps_input_addr: u32,
        ps_in_control: u32,
        ps_input_cntl: Vec<u32>,
        ps_input_splits: Vec<(u8, u8)>,
        vs_out_config: u32,
        ps_col_format: u32,
        ps_shader_mask: u32,
        ps_z_format: u32,
        db_shader_control: u32,
        ps_quad_mask: bool,
        ps_baryc_cntl: u32,
        ps_per_sample: bool,
        vs_clip_cntl: u32,
        vs_pos_format: u32,
        mesh_max_vertices: u32,
        mesh_max_primitives: u32,
        mesh_topology: MeshTopology,
        ngg_es_verts: u32,
        payload_bytes: u32,
        dispatch_threads: bool,
        host_gfx: HostGfx,
        pack_half_not_rtz: bool,
        native_mix_f16: bool,
        float_mode: u8,
        host_rounds_halves_toward_zero: bool,
        host_fragment_barycentric: bool,
        entry_point: String,
        strip_custom_ext_for_validation: bool,
        harness: Option<crate::harness::Mode>,
        probe: Option<Probe>,
        card_formats: [u128; 2],
        full_buffers: bool,
        gfx11_native_buffers: bool,
        gfx11_mix_flushes_denormals: bool,
        card_missed: Option<u64>,
        card_range: Option<(u32, u32)>,
        card_check: Option<u64>,
        card_check_program: u32,
        card_check_takes: bool,
        vertex_buffer_extents: HashedVertexExtents,
        table_cbvs: HashedTableCbvs,
    }

    fn legacy(o: &ShaderOptions) -> Legacy {
        Legacy {
            stage: o.stage,
            compute_derivative_groups: o.target.compute_derivative_groups,
            wave64: o.wave64,
            vgprs: o.vgprs,
            workgroup_size: o.workgroup_size,
            lds_bytes: o.lds_bytes,
            scratch_bytes: o.scratch_bytes,
            user_sgpr_count: o.user_sgpr_count,
            user_sgpr_base: o.user_sgpr_base,
            ps_output_kinds: o.ps_output_kinds,
            compute_rsrc2: o.compute_rsrc2,
            ps_input_addr: o.ps_input_addr,
            ps_in_control: o.ps_in_control,
            ps_input_cntl: o.ps_input_cntl.clone(),
            ps_input_splits: o.ps_input_splits.clone(),
            vs_out_config: o.vs_out_config,
            ps_col_format: o.ps_col_format,
            ps_shader_mask: o.ps_shader_mask,
            ps_z_format: o.ps_z_format,
            db_shader_control: o.db_shader_control,
            ps_quad_mask: false,
            ps_baryc_cntl: o.ps_baryc_cntl,
            ps_per_sample: o.ps_per_sample,
            vs_clip_cntl: o.vs_clip_cntl,
            vs_pos_format: o.vs_pos_format,
            mesh_max_vertices: o.mesh_max_vertices,
            mesh_max_primitives: o.mesh_max_primitives,
            mesh_topology: o.mesh_topology,
            ngg_es_verts: o.ngg_es_verts,
            payload_bytes: o.payload_bytes,
            dispatch_threads: o.dispatch_threads,
            host_gfx: o.target.gfx,
            pack_half_not_rtz: o.target.pack_half_not_rtz,
            native_mix_f16: o.target.native_mix_f16,
            float_mode: o.float_mode,
            host_rounds_halves_toward_zero: o.target.rounds_halves_toward_zero,
            host_fragment_barycentric: o.target.fragment_barycentric,
            entry_point: o.entry_point.clone(),
            strip_custom_ext_for_validation: o.strip_custom_ext_for_validation,
            harness: o.harness,
            probe: o.probe,
            card_formats: o.card_formats,
            full_buffers: o.full_buffers,
            gfx11_native_buffers: o.target.gfx11_native_buffers,
            gfx11_mix_flushes_denormals: o.target.gfx11_mix_flushes_denormals,
            card_missed: o.card_missed,
            card_range: o.card_range,
            card_check: o.card_check,
            card_check_program: o.card_check_program,
            card_check_takes: o.card_check_takes,
            vertex_buffer_extents: o.vertex_buffer_extents,
            table_cbvs: o.table_cbvs.clone(),
        }
    }

    fn every_field_set() -> ShaderOptions {
        let mut regs = [None; PROBE_REGS];
        regs[0] = Some(ProbeReg::Scalar(3));
        regs[5] = Some(ProbeReg::Vector(7));
        ShaderOptions {
            stage: ShaderStage::Pixel,
            target: Target::default(),
            wave64: false,
            vgprs: 37,
            workgroup_size: [3, 5, 7],
            lds_bytes: 11,
            scratch_bytes: 13,
            user_sgpr_count: 17,
            user_sgpr_base: 19,
            ps_output_kinds: [1, 2, 0, 1, 2, 0, 1, 2],
            compute_rsrc2: 23,
            ps_input_addr: 29,
            ps_in_control: 31,
            ps_input_cntl: vec![41, 43],
            ps_input_splits: vec![(1, 2), (3, 4)],
            vs_out_config: 47,
            ps_col_format: 53,
            ps_shader_mask: 59,
            ps_z_format: 61,
            db_shader_control: 67,
            ps_baryc_cntl: 71,
            ps_per_sample: true,
            ps_dual_source: false,
            vs_clip_cntl: 73,
            vs_pos_format: 79,
            mesh_max_vertices: 83,
            mesh_max_primitives: 89,
            mesh_topology: MeshTopology::Lines,
            mesh_statistics: false,
            mesh_rows: false,
            ngg_es_verts: 97,
            payload_bytes: 101,
            dispatch_threads: true,
            float_mode: 0xc3,
            lz_normal: true,
            entry_point: "entry".to_string(),
            strip_custom_ext_for_validation: true,
            harness: Some(Mode { trace: true, block: Some(103), loads: None }),
            probe: Some(Probe::Compute(ComputeProbe {
                ring: 227,
                after: 229,
                group: ProbeGroup::Each([233, 239, 241]),
                regs,
        })),
            card_formats: [271, 277],
            full_buffers: true,
            card_missed: Some(281),
            card_range: Some((283, 293)),
            card_check: Some(307),
            card_check_program: 311,
            card_check_takes: true,
            vertex_buffer_extents: HashedVertexExtents(true),
            table_cbvs: HashedTableCbvs(vec![UsedResource {
                kind: ResourceType::Cbv,
                root: RootType::Table,
                table_offset_dwords: 313,
                lower_bound: 317,
                stride: 331,
                dwords: 4,
                user_data: 5,
                slot: 6,
            }]),
            rq_null_tlas_counter: None,
            ray_diag_counter: None,
            fwd_mask: 0,
        
            pixel_reads: HashedPixelReads::default(),
            variants: None,
        }
    }

    fn native_targets() -> Vec<Target> {
        let mut targets = Vec::new();
        for gfx in [HostGfx::Gfx10_3, HostGfx::Gfx11, HostGfx::Gfx12] {
            for bits in 0..256u32 {
                let on = |bit: u32| bits >> bit & 1 != 0;
                targets.push(Target {
                    gfx,
                    compute_derivative_groups: [on(0), on(1)],
                    pack_half_not_rtz: on(2),
                    native_mix_f16: on(3),
                    rounds_halves_toward_zero: on(4),
                    fragment_barycentric: on(5),
                    gfx11_native_buffers: on(6),
                    gfx11_mix_flushes_denormals: on(7),
                    ..Target::default()
                });
            }
        }
        targets
    }

    #[test]
    fn native_targets_key_every_program_as_before() {
        for program in [ShaderOptions::default(), every_field_set()] {
            let mut keys = HashSet::new();
            for target in native_targets() {
                assert!(target.native());
                let options = ShaderOptions { target, ..program.clone() };
                let key = bytes(&options);
                assert_eq!(key, bytes(&legacy(&options)), "{target:?}");
                keys.insert(key);
            }
            assert_eq!(keys.len(), 3 * 256);
        }
    }

    #[test]
    fn a_seam_not_native_changes_the_key() {
        for program in [ShaderOptions::default(), every_field_set()] {
            for host in [Target::default(), Target { gfx: HostGfx::Gfx11, native_mix_f16: true, ..Target::default() }] {
                let mut keys = HashSet::new();
                for descriptors in [Descriptors::Raw, Descriptors::Indexed] {
                    for addresses in [Addresses::Identity, Addresses::Rebased] {
                        for wave64 in [Wave64::Native, Wave64::Paired] {
                            for ray_nodes in [RayNodes::Native, RayNodes::Lowered, RayNodes::Structures] {
                                let target = Target { descriptors, addresses, wave64, ray_nodes, ..host };
                                let options = ShaderOptions { target, ..program.clone() };
                                let key = bytes(&options);
                                let before = bytes(&legacy(&options));
                                assert_eq!(key == before, target.native(), "{target:?}");
                                keys.insert(key);
                            }
                        }
                    }
                }
                assert_eq!(keys.len(), 2 * 2 * 2 * 3);
            }
        }
    }

    #[test]
    fn top_level_by_slot_is_in_the_key_and_title_address_is_not() {
        let nvidia = Target {
            descriptors: Descriptors::Indexed,
            addresses: Addresses::Rebased,
            ray_nodes: RayNodes::Structures,
            nvidia_shapes: true,
            ..Target::default()
        };
        for program in [ShaderOptions::default(), every_field_set()] {
            assert_eq!(bytes(&program), bytes(&legacy(&program)));
            for host in [Target::default(), nvidia] {
                let off = ShaderOptions { target: Target { top_level: TopLevel::TitleAddress, ..host }, ..program.clone() };
                let on = ShaderOptions { target: Target { top_level: TopLevel::Slot, ..host }, ..program.clone() };
                assert_eq!(off.target, host);
                assert_eq!(
                    bytes(&on),
                    [bytes(&off), b"pengvin-target-top-level-v1".to_vec(), vec![TopLevel::Slot as u8]].concat(),
                    "{host:?}"
                );
            }
        }
    }

    #[test]
    fn the_quad_mask_word_keys_pixel_stages_only() {
        for program in [ShaderOptions::default(), every_field_set()] {
            let word = ShaderOptions { target: Target { quad_mask_word: true, ..program.target }, ..program.clone() };
            assert_eq!(bytes(&program), bytes(&legacy(&program)));
            assert_eq!(bytes(&word) != bytes(&program), program.stage == ShaderStage::Pixel, "{:?}", program.stage);
        }
    }

    #[test]
    fn the_nvidia_shapes_fact_adds_its_marker_to_a_key_and_a_host_without_it_keys_as_before() {
        let marker = b"pengvin-target-nvidia-shapes-v1".to_vec();
        let hosts = [
            Target::default(),
            Target { gfx: HostGfx::Gfx12, native_mix_f16: true, ..Target::default() },
            Target { uniform_mesh_outputs: true, widen_rcp_f16: true, split_utof: true, ..Target::default() },
            Target {
                descriptors: Descriptors::Indexed,
                addresses: Addresses::Rebased,
                ray_nodes: RayNodes::Structures,
                ..Target::default()
            },
        ];
        for program in [ShaderOptions::default(), every_field_set()] {
            for host in hosts {
                assert!(!host.nvidia_shapes);
                let off = ShaderOptions { target: host, ..program.clone() };
                let on = ShaderOptions { target: Target { nvidia_shapes: true, ..host }, ..program.clone() };
                assert_eq!(bytes(&on), [bytes(&off), marker.clone()].concat(), "{host:?}");
            }
        }
    }

    #[test]
    fn the_extra_facts_hash_in_the_order_cached_keys_were_made_with() {
        // The fact that `defer_reg_stores` was still has its slot, written false, so no cached key changes.
        let marker = b"pengvin-target-facts-v1";
        let hosts = [
            Target { turns: false, ..Target::default() },
            Target {
                descriptors: Descriptors::Indexed,
                addresses: Addresses::Rebased,
                ray_nodes: RayNodes::Structures,
                nvidia_shapes: true,
                keeps_nan_payloads: false,
                log2: false,
                split_utof: true,
                denorm_independence: super::DenormIndependence::All,
                ..Target::default()
            },
        ];
        for target in hosts {
            let key = bytes(&ShaderOptions { target, ..ShaderOptions::default() });
            let want = [
                marker.to_vec(),
                bytes(&target.stencil_export),
                bytes(&target.lds_limits),
                bytes(&target.uniform_mesh_outputs),
                bytes(&target.guarded_lane_shuffle),
                bytes(&target.widen_rcp_f16),
                bytes(&false),
                bytes(&target.turns),
                bytes(&target.log2),
                bytes(&target.flushes_f32_denormals),
                bytes(&target.denorm_independence),
                bytes(&target.keeps_nan_payloads),
                bytes(&target.split_utof),
            ]
            .concat();
            assert!(key.windows(want.len()).any(|at| at == want), "{target:?}");
        }
    }

    #[test]
    fn each_extra_fact_changes_the_key_from_native_default() {
        use super::LdsLimits;
        for program in [ShaderOptions::default(), every_field_set()] {
            let base = bytes(&program);
            assert_eq!(base, bytes(&legacy(&program)));
            let variants = [
                Target { stencil_export: false, ..Target::default() },
                Target { lds_limits: LdsLimits { compute: 49_152, ..LdsLimits::DEFAULT }, ..Target::default() },
                Target { lds_limits: LdsLimits { mesh: 16_384, ..LdsLimits::DEFAULT }, ..Target::default() },
                Target { lds_limits: LdsLimits { task: 32_768, ..LdsLimits::DEFAULT }, ..Target::default() },
                Target { uniform_mesh_outputs: true, ..Target::default() },
                Target { guarded_lane_shuffle: true, ..Target::default() },
                Target { widen_rcp_f16: true, ..Target::default() },
                Target { turns: false, ..Target::default() },
                Target { keeps_nan_payloads: false, ..Target::default() },
                Target { split_utof: true, ..Target::default() },
                Target { turns: false, widen_rcp_f16: true, ..Target::default() },
                Target { flushes_f32_denormals: false, ..Target::default() },
                Target { denorm_independence: super::DenormIndependence::All, ..Target::default() },
                Target { denorm_independence: super::DenormIndependence::None, ..Target::default() },
            ];
            let mut keys = HashSet::new();
            keys.insert(base);
            for target in variants {
                assert!(!target.default_extra_facts(), "{target:?}");
                let options = ShaderOptions { target, ..program.clone() };
                let key = bytes(&options);
                assert_ne!(key, bytes(&legacy(&options)), "{target:?}");
                assert!(keys.insert(key), "duplicate key for {target:?}");
            }
        }
    }
}
