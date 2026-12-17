//! Compute-emulated mesh shaders (`emulate_mesh`) for GPUs without `VK_EXT_mesh_shader`
//! (e.g. RDNA 1 / Navi 12 / Radeon Pro V540).
//!
//! Each mesh workgroup `g` writes its primitives, vertex positions, optional clip/cull distances,
//! and per-vertex / per-primitive `Location` outputs into a device-local BDA buffer `MeshOut` at
//! `mesh_out_va + min(g, groups_cap) * group_bytes`.
//!
//! A matching synthetic vertex shader (`emit_mesh_fallback_vs`) then draws `max_p * verts_per_prim`
//! vertices per instance (`instance = g`), loading the triangle's vertex indices and attributes from
//! `MeshOut[g]` and emitting `NaN` positions for culled primitives.

use super::builder::{SpirvBuilder, StructKind};
use super::ops::*;
use super::{MeshTopology, MESH_OUT_VS_DWORD};

/// Describes one mesh pipeline's per-group byte layout in `MeshOut` and the `Location` outputs
/// that `emit_mesh_fallback_vs` must read and forward to the fragment shader.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MeshFallbackLayout {
    pub max_v: u32,
    pub max_p: u32,
    pub verts_per_prim: u32,
    pub topology: MeshTopology,
    pub prims_off: u32,
    pub pos_off: u32,
    pub clip_off: u32,
    pub clip_count: u32,
    pub cull_count: u32,
    pub params_off: u32,
    pub slot_len: u32,
    pub param_slots: u32,
    pub group_bytes: u32,
    /// `(location, per_primitive, half)` actually written by the mesh shader.
    pub outputs: Vec<(u32, bool, bool)>,
}

impl MeshFallbackLayout {
    pub fn new(
        max_v: u32,
        max_p: u32,
        topology: MeshTopology,
        clip_count: u32,
        cull_count: u32,
        param_slots: u32,
    ) -> Self {
        let max_v = max_v.clamp(1, 256);
        let max_p = max_p.clamp(1, 256);
        let verts_per_prim = match topology {
            MeshTopology::Triangles => 3,
            MeshTopology::Lines => 2,
            MeshTopology::Points => 1,
        };
        let prims_off = 0u32;
        let pos_off = (max_p * 4 + 15) & !15;
        let clip_off = pos_off + max_v * 16;
        let clip_bytes = max_v * (clip_count + cull_count) * 4;
        let params_off = (clip_off + clip_bytes + 15) & !15;
        let slot_len = max_v.max(max_p);
        let param_slots = param_slots.clamp(1, 32);
        let group_bytes = params_off + param_slots * slot_len * 16;
        Self {
            max_v,
            max_p,
            verts_per_prim,
            topology,
            prims_off,
            pos_off,
            clip_off,
            clip_count,
            cull_count,
            params_off,
            slot_len,
            param_slots,
            group_bytes,
            outputs: Vec::new(),
        }
    }

    pub fn record_output(&mut self, loc: u32, per_primitive: bool, half: bool) {
        if loc < self.param_slots && !self.outputs.iter().any(|&(l, _, _)| l == loc) {
            self.outputs.push((loc, per_primitive, half));
        }
    }

    /// Maximum number of real groups that fit in `buf_bytes` (leaving 1 extra slot at `cap` as sink).
    pub fn groups_cap(&self, buf_bytes: u64) -> u32 {
        let stride = u64::from(self.group_bytes.max(16));
        let total = buf_bytes / stride;
        total.saturating_sub(1).min(u64::from(u32::MAX - 1)) as u32
    }
}

fn bda_ptr(b: &mut SpirvBuilder, addr: u32, ty: u32, tag: u32) -> u32 {
    let blk_ty = b.ty_phys_buf_block(ty, tag);
    let blk_ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, blk_ty);
    let blk_ptr = b.emit_res(OP_CONVERT_U_TO_PTR, blk_ptr_ty, &[addr]);
    let elem_ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, ty);
    let zero = b.const_u32(0);
    b.access_chain(elem_ptr_ty, blk_ptr, &[zero])
}

fn pack_u64(b: &mut SpirvBuilder, lo: u32, hi: u32) -> u32 {
    let u64_ty = b.ty_u64();
    let lo64 = b.emit_res(OP_U_CONVERT, u64_ty, &[lo]);
    let hi64 = b.emit_res(OP_U_CONVERT, u64_ty, &[hi]);
    let c32 = b.const_u32(32);
    let shifted = b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[hi64, c32]);
    b.emit_res(OP_BITWISE_OR, u64_ty, &[lo64, shifted])
}

/// Emit the synthetic vertex shader matching `layout`.
/// Reads `[mesh_out_va_lo, mesh_out_va_hi, groups_cap]` from push constants `MESH_OUT_VS_DWORD..+3`.
pub fn emit_mesh_fallback_vs(layout: &MeshFallbackLayout) -> Vec<u32> {
    let mut b = SpirvBuilder::new(EXEC_MODEL_VERTEX, "main");
    let u32_ty = b.ty_u32();
    let u64_ty = b.ty_u64();
    let f32_ty = b.ty_f32();
    let bool_ty = b.ty_bool();
    let vec4_ty = b.ty_vec4_f32();

    // Built-in inputs: VertexIndex, InstanceIndex
    let in_u32_ptr = b.ty_ptr(SC_INPUT, u32_ty);
    let vert_idx_var = b.global_var(in_u32_ptr, SC_INPUT);
    b.decorate(vert_idx_var, DEC_BUILTIN, &[BUILTIN_VERTEX_INDEX]);
    b.add_interface_var(vert_idx_var);

    let inst_idx_var = b.global_var(in_u32_ptr, SC_INPUT);
    b.decorate(inst_idx_var, DEC_BUILTIN, &[BUILTIN_INSTANCE_INDEX]);
    b.add_interface_var(inst_idx_var);

    // Built-in output block: Position (+ optional ClipDistance / CullDistance)
    let mut members = vec![vec4_ty];
    if layout.clip_count > 0 {
        b.add_capability(CAP_CLIP_DISTANCE);
        members.push(b.ty_array(f32_ty, layout.clip_count));
    }
    if layout.cull_count > 0 {
        b.add_capability(CAP_CULL_DISTANCE);
        members.push(b.ty_array(f32_ty, layout.cull_count));
    }
    let out_blk_ty = b.ty_struct(members, StructKind::MeshVertexBlock);
    b.decorate(out_blk_ty, DEC_BLOCK, &[]);
    b.member_decorate(out_blk_ty, 0, DEC_BUILTIN, &[BUILTIN_POSITION]);
    let mut m_idx = 1u32;
    let clip_member = if layout.clip_count > 0 {
        b.member_decorate(out_blk_ty, m_idx, DEC_BUILTIN, &[BUILTIN_CLIP_DISTANCE]);
        let m = m_idx;
        m_idx += 1;
        Some(m)
    } else {
        None
    };
    let cull_member = if layout.cull_count > 0 {
        b.member_decorate(out_blk_ty, m_idx, DEC_BUILTIN, &[BUILTIN_CULL_DISTANCE]);
        Some(m_idx)
    } else {
        None
    };
    let out_blk_ptr = b.ty_ptr(SC_OUTPUT, out_blk_ty);
    let out_blk_var = b.global_var(out_blk_ptr, SC_OUTPUT);
    b.add_interface_var(out_blk_var);

    // Location output variables
    let mut param_vars = Vec::with_capacity(layout.outputs.len());
    for &(loc, per_prim, half) in &layout.outputs {
        let ty = if half {
            b.add_capability(CAP_FLOAT16);
            b.add_capability(CAP_STORAGE_INPUT_OUTPUT_16);
            let f16_ty = b.ty_f16();
            b.ty_vec(f16_ty, 4)
        } else {
            vec4_ty
        };
        let ptr_ty = b.ty_ptr(SC_OUTPUT, ty);
        let v = b.global_var(ptr_ty, SC_OUTPUT);
        b.decorate(v, DEC_LOCATION, &[loc]);
        if per_prim {
            b.decorate(v, DEC_FLAT, &[]);
        }
        b.add_interface_var(v);
        param_vars.push((loc, per_prim, half, v, ty));
    }

    let pc_var = b.push_constants_var();
    b.add_interface_var(pc_var);

    let entry = b.alloc_id();
    b.enter_entry_block(entry);

    let c0 = b.const_u32(0);
    let pc_ptr_ty = b.ty_ptr(SC_PUSH_CONSTANT, u32_ty);
    let i_lo = b.const_u32(MESH_OUT_VS_DWORD);
    let i_hi = b.const_u32(MESH_OUT_VS_DWORD + 1);
    let i_cap = b.const_u32(MESH_OUT_VS_DWORD + 2);
    let p_lo = b.access_chain(pc_ptr_ty, pc_var, &[c0, i_lo]);
    let p_hi = b.access_chain(pc_ptr_ty, pc_var, &[c0, i_hi]);
    let p_cap = b.access_chain(pc_ptr_ty, pc_var, &[c0, i_cap]);
    let va_lo = b.load(u32_ty, p_lo);
    let va_hi = b.load(u32_ty, p_hi);
    let groups_cap = b.load(u32_ty, p_cap);
    let base_va = pack_u64(&mut b, va_lo, va_hi);

    let vert_idx = b.load(u32_ty, vert_idx_var);
    let inst_idx = b.load(u32_ty, inst_idx_var);

    let vpp = b.const_u32(layout.verts_per_prim);
    let prim_idx = b.emit_res(OP_U_DIV, u32_ty, &[vert_idx, vpp]);
    let corner = b.emit_res(OP_U_MOD, u32_ty, &[vert_idx, vpp]);

    let in_cap = b.emit_res(OP_U_LESS_THAN, bool_ty, &[inst_idx, groups_cap]);
    let max_p_c = b.const_u32(layout.max_p);
    let in_prim = b.emit_res(OP_U_LESS_THAN, bool_ty, &[prim_idx, max_p_c]);
    let g_clamped = b.select(u32_ty, in_cap, inst_idx, groups_cap);
    let p_clamped = b.select(u32_ty, in_prim, prim_idx, c0);

    let g64 = b.emit_res(OP_U_CONVERT, u64_ty, &[g_clamped]);
    let stride64 = b.const_u64(u64::from(layout.group_bytes));
    let g_off = b.emit_res(OP_I_MUL, u64_ty, &[g64, stride64]);
    let group_va = b.emit_res(OP_I_ADD, u64_ty, &[base_va, g_off]);

    // Load prim_word at group_va + prims_off + p_clamped * 4
    let p64 = b.emit_res(OP_U_CONVERT, u64_ty, &[p_clamped]);
    let c4_64 = b.const_u64(4);
    let prim_off64 = b.emit_res(OP_I_MUL, u64_ty, &[p64, c4_64]);
    let prim_addr = b.emit_res(OP_I_ADD, u64_ty, &[group_va, prim_off64]);
    let prim_ptr = bda_ptr(&mut b, prim_addr, u32_ty, 4);
    let prim_word = b.load_aligned(u32_ty, prim_ptr, 4);

    let c31 = b.const_u32(31);
    let cull_bit = b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[prim_word, c31]);
    let not_culled = b.emit_res(OP_I_EQUAL, bool_ty, &[cull_bit, c0]);
    let valid_range = b.emit_res(OP_LOGICAL_AND, bool_ty, &[in_cap, in_prim]);
    let live = b.emit_res(OP_LOGICAL_AND, bool_ty, &[valid_range, not_culled]);

    let live_lbl = b.alloc_id();
    let dead_lbl = b.alloc_id();
    let merge_lbl = b.alloc_id();
    b.selection_merge(merge_lbl);
    b.branch_cond(live, live_lbl, dead_lbl);

    // Dead / culled primitive: output NaN position so rasterizer discards triangle
    b.label(dead_lbl);
    let nan_u = b.const_u32(0x7fc0_0000);
    let nan_f = b.bitcast(f32_ty, nan_u);
    let nan_v4 = b.composite_construct(vec4_ty, &[nan_f, nan_f, nan_f, nan_f]);
    let out_vec4_ptr = b.ty_ptr(SC_OUTPUT, vec4_ty);
    let pos_ptr_dead = b.access_chain(out_vec4_ptr, out_blk_var, &[c0]);
    b.store(pos_ptr_dead, nan_v4);
    b.branch(merge_lbl);

    // Live primitive: extract v_idx and copy pos + clip/cull + params
    b.label(live_lbl);
    let c10 = b.const_u32(10);
    let shift = b.emit_res(OP_I_MUL, u32_ty, &[corner, c10]);
    let shifted = b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[prim_word, shift]);
    let mask9 = b.const_u32(0x1FF);
    let v_raw = b.emit_res(OP_BITWISE_AND, u32_ty, &[shifted, mask9]);
    let max_v_c = b.const_u32(layout.max_v);
    let v_ok = b.emit_res(OP_U_LESS_THAN, bool_ty, &[v_raw, max_v_c]);
    let v_idx = b.select(u32_ty, v_ok, v_raw, c0);
    let v64 = b.emit_res(OP_U_CONVERT, u64_ty, &[v_idx]);

    // Position: group_va + pos_off + v_idx * 16
    let c16_64 = b.const_u64(16);
    let pos_base = b.const_u64(u64::from(layout.pos_off));
    let v_off16 = b.emit_res(OP_I_MUL, u64_ty, &[v64, c16_64]);
    let pos_rel = b.emit_res(OP_I_ADD, u64_ty, &[pos_base, v_off16]);
    let pos_addr = b.emit_res(OP_I_ADD, u64_ty, &[group_va, pos_rel]);
    let pos_bda = bda_ptr(&mut b, pos_addr, vec4_ty, 16);
    let pos_val = b.load_aligned(vec4_ty, pos_bda, 16);
    let pos_ptr = b.access_chain(out_vec4_ptr, out_blk_var, &[c0]);
    b.store(pos_ptr, pos_val);

    // Clip / Cull distances if any
    let cc_total = layout.clip_count + layout.cull_count;
    if cc_total > 0 {
        let out_f32_ptr = b.ty_ptr(SC_OUTPUT, f32_ty);
        let cc_stride = b.const_u64(u64::from(cc_total * 4));
        let cc_v_off = b.emit_res(OP_I_MUL, u64_ty, &[v64, cc_stride]);
        let cc_base = b.const_u64(u64::from(layout.clip_off));
        let cc_rel = b.emit_res(OP_I_ADD, u64_ty, &[cc_base, cc_v_off]);
        let cc_addr = b.emit_res(OP_I_ADD, u64_ty, &[group_va, cc_rel]);
        if let Some(m) = clip_member {
            let mc = b.const_u32(m);
            for k in 0..layout.clip_count {
                let koff = b.const_u64(u64::from(k * 4));
                let a = b.emit_res(OP_I_ADD, u64_ty, &[cc_addr, koff]);
                let p = bda_ptr(&mut b, a, f32_ty, 4);
                let fv = b.load_aligned(f32_ty, p, 4);
                let kc = b.const_u32(k);
                let dst = b.access_chain(out_f32_ptr, out_blk_var, &[mc, kc]);
                b.store(dst, fv);
            }
        }
        if let Some(m) = cull_member {
            let mc = b.const_u32(m);
            for k in 0..layout.cull_count {
                let koff = b.const_u64(u64::from((layout.clip_count + k) * 4));
                let a = b.emit_res(OP_I_ADD, u64_ty, &[cc_addr, koff]);
                let p = bda_ptr(&mut b, a, f32_ty, 4);
                let fv = b.load_aligned(f32_ty, p, 4);
                let kc = b.const_u32(k);
                let dst = b.access_chain(out_f32_ptr, out_blk_var, &[mc, kc]);
                b.store(dst, fv);
            }
        }
    }

    // Location params: group_va + params_off + (loc * slot_len + elem) * 16
    for (loc, per_prim, half, var, out_ty) in param_vars {
        let elem64 = if per_prim { p64 } else { v64 };
        let slot_off = u64::from(layout.params_off) + u64::from(loc) * u64::from(layout.slot_len) * 16;
        let slot_base = b.const_u64(slot_off);
        let elem_off = b.emit_res(OP_I_MUL, u64_ty, &[elem64, c16_64]);
        let rel = b.emit_res(OP_I_ADD, u64_ty, &[slot_base, elem_off]);
        let addr = b.emit_res(OP_I_ADD, u64_ty, &[group_va, rel]);
        let p = bda_ptr(&mut b, addr, vec4_ty, 16);
        let val = b.load_aligned(vec4_ty, p, 16);
        let out_val = if half {
            b.emit_res(OP_F_CONVERT, out_ty, &[val])
        } else {
            val
        };
        b.store(var, out_val);
    }

    b.branch(merge_lbl);
    b.label(merge_lbl);
    b.ret();
    b.finish(entry)
}

/// Emit a 1-thread compute shader that converts a `VkDispatchIndirectCommand` (`[x, y, z]`) at
/// `src_va` into a `VkDrawIndirectCommand` (`[vertex_count, min(x*y*z, groups_cap), 0, 0]`) at
/// `dst_va`.
/// Push constants `[0..6]`: `src_lo, src_hi, dst_lo, dst_hi, vertex_count, groups_cap`.
pub fn emit_mesh_indirect_prep() -> Vec<u32> {
    let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
    b.add_execution_mode(EXEC_MODE_LOCAL_SIZE, &[1, 1, 1]);
    let u32_ty = b.ty_u32();
    let u64_ty = b.ty_u64();
    let bool_ty = b.ty_bool();
    let pc_var = b.push_constants_var();
    b.add_interface_var(pc_var);

    let entry = b.alloc_id();
    b.enter_entry_block(entry);

    let c0 = b.const_u32(0);
    let pc_ptr = b.ty_ptr(SC_PUSH_CONSTANT, u32_ty);
    let mut pc = [0u32; 6];
    for (i, slot) in pc.iter_mut().enumerate() {
        let idx = b.const_u32(i as u32);
        let ptr = b.access_chain(pc_ptr, pc_var, &[c0, idx]);
        *slot = b.load(u32_ty, ptr);
    }
    let src_va = pack_u64(&mut b, pc[0], pc[1]);
    let dst_va = pack_u64(&mut b, pc[2], pc[3]);
    let vertex_count = pc[4];
    let groups_cap = pc[5];

    let c4 = b.const_u64(4);
    let c8 = b.const_u64(8);
    let c12 = b.const_u64(12);

    let p_x = bda_ptr(&mut b, src_va, u32_ty, 4);
    let a_y = b.emit_res(OP_I_ADD, u64_ty, &[src_va, c4]);
    let p_y = bda_ptr(&mut b, a_y, u32_ty, 4);
    let a_z = b.emit_res(OP_I_ADD, u64_ty, &[src_va, c8]);
    let p_z = bda_ptr(&mut b, a_z, u32_ty, 4);

    let x = b.load_aligned(u32_ty, p_x, 4);
    let y = b.load_aligned(u32_ty, p_y, 4);
    let z = b.load_aligned(u32_ty, p_z, 4);
    let xy = b.emit_res(OP_I_MUL, u32_ty, &[x, y]);
    let xyz = b.emit_res(OP_I_MUL, u32_ty, &[xy, z]);
    let le = b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[xyz, groups_cap]);
    let inst = b.select(u32_ty, le, xyz, groups_cap);

    let d0 = bda_ptr(&mut b, dst_va, u32_ty, 4);
    let da1 = b.emit_res(OP_I_ADD, u64_ty, &[dst_va, c4]);
    let d1 = bda_ptr(&mut b, da1, u32_ty, 4);
    let da2 = b.emit_res(OP_I_ADD, u64_ty, &[dst_va, c8]);
    let d2 = bda_ptr(&mut b, da2, u32_ty, 4);
    let da3 = b.emit_res(OP_I_ADD, u64_ty, &[dst_va, c12]);
    let d3 = bda_ptr(&mut b, da3, u32_ty, 4);

    b.store_aligned(d0, vertex_count, 4);
    b.store_aligned(d1, inst, 4);
    b.store_aligned(d2, c0, 4);
    b.store_aligned(d3, c0, 4);
    b.ret();
    b.finish(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spirv::{ShaderOptions, ShaderStage, Target, translate_gfx10_to_spirv};

    #[test]
    fn mesh_fallback_vs_and_indirect_prep_build() {
        let mut layout = MeshFallbackLayout::new(64, 128, MeshTopology::Triangles, 0, 0, 4);
        layout.record_output(0, false, false);
        layout.record_output(1, true, false);
        layout.record_output(2, false, true);
        let vs = emit_mesh_fallback_vs(&layout);
        assert!(vs.len() > 20 && vs[0] == 0x0723_0203);
        validate_spirv("mesh_vs", &vs);
        let prep = emit_mesh_indirect_prep();
        assert!(prep.len() > 20 && prep[0] == 0x0723_0203);
        validate_spirv("mesh_prep", &prep);
    }

    fn validate_spirv(name: &str, words: &[u32]) {
        let mut bytes = Vec::with_capacity(words.len() * 4);
        for &w in words {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        let path = std::env::temp_dir().join(format!("pengvin_test_{name}.spv"));
        std::fs::write(&path, &bytes).unwrap();
        let out = std::process::Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3"])
            .arg(&path)
            .output()
            .expect("spirv-val");
        assert!(
            out.status.success(),
            "spirv-val failed for {name}:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn mesh_shader_emulate_mesh_compiles_to_compute() {
        // Minimal GFX10 mesh shader: s_endpgm
        let code = 0xBF81_0000u32.to_le_bytes();
        let opts = ShaderOptions {
            stage: ShaderStage::Mesh,
            wave64: false,
            vgprs: 8,
            workgroup_size: [32, 1, 1],
            mesh_max_vertices: 64,
            mesh_max_primitives: 64,
            target: Target { emulate_mesh: true, ..Target::default() },
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
        assert!(compiled.mesh_fallback.is_some());
        validate_spirv("mesh_cs", &compiled.words);
        let vs = emit_mesh_fallback_vs(compiled.mesh_fallback.as_ref().unwrap());
        validate_spirv("mesh_cs_vs", &vs);
    }

    #[test]
    fn emulate_mesh_preserves_param_exports_without_a_pixel_link() {
        // exp pos0, v0..v3; exp prim0, v0; exp param0..param3, v0..v3
        let exp = |target: u32, en: u32, done: bool| -> [u32; 2] {
            [0xF800_0000 | (u32::from(done) << 11) | (target << 4) | en, 0x0302_0100]
        };
        let words: Vec<u32> = [
            exp(12, 0xF, false), // pos0
            exp(20, 0x1, false), // prim0
            exp(32, 0xF, false), // param0
            exp(33, 0xF, false), // param1
            exp(34, 0xF, false), // param2
            exp(35, 0xF, true),  // param3, done
        ]
        .into_iter()
        .flatten()
        .chain([0xBF81_0000])    // s_endpgm
        .collect();
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let expected = vec![(0, false, false), (1, false, false), (2, false, false), (3, false, false)];

        // The native mesh path supplies VS_OUT_CONFIG. Streaming mesh paths can leave it zero,
        // so the emitted parameter exports must size the fallback layout in both cases.
        for vs_out_config in [0u32, 3 << 1] {
            let opts = ShaderOptions {
                stage: ShaderStage::Mesh,
                wave64: false,
                vgprs: 8,
                workgroup_size: [32, 1, 1],
                mesh_max_vertices: 64,
                mesh_max_primitives: 64,
                vs_out_config,
                target: Target { emulate_mesh: true, ..Target::default() },
                ..ShaderOptions::default()
            };
            let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
            let layout = compiled.mesh_fallback.as_ref().expect("mesh fallback layout");
            assert_eq!(layout.param_slots, 4, "vs_out_config={vs_out_config:#x}");
            assert_eq!(layout.outputs, expected, "param1..param3 were dropped for vs_out_config={vs_out_config:#x}");
            validate_spirv("mesh_params_cs", &compiled.words);
            let vs = emit_mesh_fallback_vs(layout);
            validate_spirv("mesh_params_vs", &vs);
        }
    }
}
